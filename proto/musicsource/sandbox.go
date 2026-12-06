package musicsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"ghosthand/proto"
	"github.com/dop251/goja"
)

type Sandbox struct {
	validation  bool
	vm          *goja.Runtime
	network     Network
	handler     goja.Callable
	bufferFrom  goja.Callable
	binaryView  goja.Callable
	jobs        chan func()
	workers     sync.WaitGroup
	life        context.Context
	stop        context.CancelFunc
	timers      map[int]context.CancelFunc
	nextTimer   int
	requests    map[int]goja.Callable
	nextRequest int
	draining    bool
	ctx         context.Context
	gate        chan struct{}
	closed      bool
	logs        []string
	caps        map[string]proto.MusicPlatformCaps
	alert       *proto.MusicUpdateAlert
	alertUntil  time.Time
	initErr     error
}

func NewSandbox(ctx context.Context, script, env string, net Network) (*Sandbox, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	program, err := compile(script)
	if err != nil {
		return nil, err
	}
	s, err := initialize(ctx, program, script, env, net, false)
	if err != nil {
		s.Close()
		return nil, err
	}
	return s, nil
}

func initialize(ctx context.Context, program *goja.Program, script, env string, net Network, validation bool) (s *Sandbox, err error) {
	life, stop := context.WithCancel(context.Background())
	s = &Sandbox{
		vm: goja.New(), network: net, validation: validation, life: life, stop: stop,
		gate: make(chan struct{}, 1),
	}
	s.vm.SetMaxCallStackSize(2048)
	s.vm.SetCatchableCallStackSize(512)
	err = s.run(ctx, 10*time.Second, func() (func() bool, error) {
		if err := s.install(script, env); err != nil {
			return nil, err
		}
		if _, err := s.vm.RunProgram(program); err != nil {
			return nil, err
		}
		return func() bool {
			return s.caps != nil || s.initErr != nil
		}, nil
	})
	if s.initErr != nil {
		err = s.initErr
	}
	if s.caps == nil && s.alert != nil && (err == nil || errors.Is(err, context.DeadlineExceeded)) {
		return s, nil
	}
	return s, err
}

func (s *Sandbox) run(ctx context.Context, limit time.Duration, start func() (func() bool, error)) (err error) {
	ctx, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	stopClose := context.AfterFunc(s.life, cancel)
	defer stopClose()
	if s.life.Err() != nil {
		return s.life.Err()
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	vm := s.vm
	s.ctx, s.jobs = ctx, make(chan func(), 128)
	s.timers = make(map[int]context.CancelFunc)
	s.requests, s.nextRequest = make(map[int]goja.Callable), 0
	defer func() {
		cancel()
		s.workers.Wait()
		s.drainRequests()
		s.ctx, s.jobs, s.timers, s.requests = nil, nil, nil, nil
	}()
	interrupted := make(chan struct{})
	stop := context.AfterFunc(ctx, func() { vm.Interrupt("execution timeout"); close(interrupted) })
	defer func() {
		if !stop() {
			<-interrupted
		}
		vm.ClearInterrupt()
		if v := recover(); v != nil {
			if cause, ok := v.(error); ok {
				err = cause
			} else {
				err = fmt.Errorf("script error: %v", v)
			}
		}
		var overflow *goja.StackOverflowError
		var interrupted *goja.InterruptedError
		switch {
		case errors.As(err, &overflow):
			err = fmt.Errorf("maximum script call stack size exceeded%s", overflow.Error())
		case errors.As(err, &interrupted):
			if ctx.Err() != nil {
				err = fmt.Errorf("script execution interrupted: %w", ctx.Err())
			} else {
				err = fmt.Errorf("script execution interrupted: %v", interrupted.Value())
			}
		}
		if err != nil && len(err.Error()) > 4096 {
			err = errors.New(err.Error()[:4096])
		}
	}()
	done, err := start()
	if err != nil {
		return err
	}
	var alertTimer *time.Timer
	defer func() {
		if alertTimer != nil {
			alertTimer.Stop()
		}
	}()
	for !done() {
		var alertExpired <-chan time.Time
		if s.caps == nil && !s.alertUntil.IsZero() {
			if alertTimer == nil {
				alertTimer = time.NewTimer(time.Until(s.alertUntil))
			}
			alertExpired = alertTimer.C
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-alertExpired:
			return nil
		case f := <-s.jobs:
			f()
		}
	}
	return nil
}

// Settle requests before this VM is reused. Retry callbacks can queue more
// cancellations, but all delivery stays on the current VM thread.
func (s *Sandbox) drainRequests() {
	if len(s.requests) == 0 {
		return
	}
	s.draining = true
	defer func() { s.draining = false }()
	deadline := time.Now().Add(150 * time.Millisecond)
	interrupted := make(chan struct{})
	timer := time.AfterFunc(time.Until(deadline), func() {
		s.vm.Interrupt("request cleanup timeout")
		close(interrupted)
	})
	defer func() {
		if !timer.Stop() {
			<-interrupted
		}
		s.vm.ClearInterrupt()
	}()
	start := s.nextRequest
	for id := range s.requests {
		start = min(start, id)
	}
	for id, delivered := start, 0; id < s.nextRequest && delivered < 256 && time.Now().Before(deadline); id++ {
		cb, pending := s.requests[id]
		if !pending {
			continue
		}
		delete(s.requests, id)
		delivered++
		func() {
			defer func() { _ = recover() }()
			_, _ = cb(goja.Undefined(), s.vm.NewGoError(context.Canceled), goja.Null(), goja.Null())
		}()
	}
}

func enqueue(ctx context.Context, jobs chan func(), f func()) {
	select {
	case <-ctx.Done():
	case jobs <- f:
	}
}

func (s *Sandbox) log(text string) {
	if len(text) > 1024 {
		text = text[:1024]
	}
	if len(s.logs) == 50 {
		s.logs = append(s.logs[:0], s.logs[1:]...)
	}
	s.logs = append(s.logs, text)
}

func (s *Sandbox) Logs() []string {
	s.gate <- struct{}{}
	defer func() { <-s.gate }()
	return slices.Clone(s.logs)
}

func (s *Sandbox) install(script, env string) error {
	vm := s.vm
	lx := vm.NewObject()
	m := ParseMetadata(script)
	metadata := map[string]any{"name": m.Name, "description": m.Description, "version": m.Version, "author": m.Author, "homepage": m.Homepage, "repository": m.Repository, "update_url": m.UpdateURL, "rawScript": script}
	for name, v := range map[string]any{
		"version": "2.0.0", "env": env, "currentScriptInfo": metadata,
		"EVENT_NAMES": map[string]string{"request": "request", "inited": "inited", "updateAlert": "updateAlert"},
		"request":     s.request,
		"on": func(call goja.FunctionCall) goja.Value {
			fn, ok := goja.AssertFunction(call.Argument(1))
			if !ok {
				panic(vm.NewTypeError("invalid lx.on handler"))
			}
			event := call.Argument(0).String()
			if event == "request" {
				s.handler = fn
			} else {
				s.log("lx.on: ignored unsupported event " + event)
			}
			return s.resolved()
		},
		"send": func(call goja.FunctionCall) goja.Value {
			v, _ := call.Argument(1).(*goja.Object)
			switch call.Argument(0).String() {
			case "inited":
				if s.caps == nil && s.initErr == nil {
					if v == nil {
						s.initErr = errors.New("inited requires an options object")
					} else {
						s.caps, s.initErr = readCaps(vm, v.Get("sources"))
					}
				}
			case "updateAlert":
				s.alert = &proto.MusicUpdateAlert{}
				if s.alertUntil.IsZero() {
					s.alertUntil = time.Now().Add(1500 * time.Millisecond)
				}
				if v != nil {
					s.alert.Log = shortString(v.Get("log"), 4096)
					s.alert.UpdateURL = shortString(v.Get("updateUrl"), 2048)
				}
			}
			return s.resolved()
		},
	} {
		if err := lx.Set(name, v); err != nil {
			return err
		}
	}
	for name, v := range map[string]any{
		"lx": lx, "window": vm.GlobalObject(), "self": vm.GlobalObject(), "global": vm.GlobalObject(),
		"__log": s.log, "__parseURL": parseURL, "__params": parseParams, "__escapeParam": escapeParam,
		"__decode": s.decode, "__encode": s.encode,
		"__timeout": s.timer, "__clearTimeout": func(id int) {
			if stop := s.timers[id]; stop != nil {
				stop()
				delete(s.timers, id)
			}
		},
		"__aes": s.aes, "__rsa": s.rsa, "__md5": s.md5, "__random": s.random, "__zlib": s.zlib,
	} {
		if err := vm.Set(name, v); err != nil {
			return err
		}
	}
	if _, err := vm.RunString(polyfill); err != nil {
		return err
	}
	buffer := vm.Get("Buffer").ToObject(vm)
	s.bufferFrom, _ = goja.AssertFunction(buffer.Get("from"))
	view, err := vm.RunString(`((isView, Bytes) => value => isView(value) ? new Bytes(value.buffer, value.byteOffset, value.byteLength) : null)(ArrayBuffer.isView, Uint8Array)`)
	if err == nil {
		s.binaryView, _ = goja.AssertFunction(view)
	}
	return err
}

func (s *Sandbox) resolved() goja.Value {
	p, resolve, _ := s.vm.NewPromise()
	_ = resolve(goja.Undefined())
	return s.vm.ToValue(p)
}

func (s *Sandbox) timer(call goja.FunctionCall) goja.Value {
	fn, ok := goja.AssertFunction(call.Argument(0))
	if !ok {
		panic(s.vm.NewTypeError("timer requires a function"))
	}
	if s.draining {
		return s.vm.ToValue(0)
	}
	if len(s.timers) >= 64 {
		panic(s.vm.NewTypeError("too many timers"))
	}
	delay := time.Duration(max(4, min(1800000, call.Argument(1).ToInteger()))) * time.Millisecond
	repeating := call.Argument(2).ToBoolean()
	if repeating {
		floor := time.Second
		if s.validation {
			floor = 100 * time.Millisecond
		}
		delay = max(delay, floor)
	}
	args := slices.Clone(call.Arguments[min(len(call.Arguments), 3):])
	s.nextTimer++
	id := s.nextTimer
	ctx, cancel := context.WithCancel(s.ctx)
	s.timers[id] = cancel
	jobs := s.jobs
	s.workers.Add(1)
	go func() {
		defer s.workers.Done()
		timer := time.NewTimer(delay)
		defer timer.Stop()
		for fired := 1; ; fired++ {
			select {
			case <-ctx.Done():
				return
			case <-timer.C:
			}
			last := !repeating || fired == 8
			enqueue(ctx, jobs, func() {
				if ctx.Err() != nil {
					return
				}
				if last {
					delete(s.timers, id)
					cancel()
				}
				if _, err := fn(goja.Undefined(), args...); err != nil {
					var interrupted *goja.InterruptedError
					if errors.As(err, &interrupted) {
						panic(err)
					}
					s.log("timer callback: " + err.Error())
				}
			})
			if last {
				return
			}
			timer.Reset(delay)
		}
	}()
	return s.vm.ToValue(id)
}

func shortString(v goja.Value, limit int) string {
	if v == nil || goja.IsUndefined(v) || goja.IsNull(v) {
		return ""
	}
	text := v.String()
	return text[:min(len(text), limit)]
}

func readCaps(vm *goja.Runtime, value goja.Value) (map[string]proto.MusicPlatformCaps, error) {
	if value == nil || goja.IsUndefined(value) || goja.IsNull(value) {
		return nil, errors.New("inited.sources is missing")
	}
	caps := map[string]proto.MusicPlatformCaps{}
	sources := value.ToObject(vm)
	keys := sources.Keys()
	if len(keys) > 32 {
		return nil, errors.New("excessive platform declarations")
	}
	for _, key := range keys {
		if key == "" || len(key) > 40 || strings.ContainsAny(key, " \t\r\n") {
			return nil, errors.New("invalid or excessive platform declarations")
		}
		item, ok := sources.Get(key).(*goja.Object)
		if !ok {
			return nil, fmt.Errorf("invalid platform capabilities: %s", key)
		}
		actions, actionsOK := capabilityList(item.Get("actions"), 16)
		qualities, qualitiesOK := capabilityList(item.Get("qualitys"), 20)
		if !actionsOK || !qualitiesOK {
			return nil, errors.New("excessive platform capabilities")
		}
		c := proto.MusicPlatformCaps{Actions: actions, Qualitys: qualities}
		c.Actions = slices.DeleteFunc(c.Actions, func(a string) bool { return !slices.Contains([]string{"musicUrl", "musicSearch", "lyric", "pic"}, a) })
		c.Qualitys = slices.DeleteFunc(c.Qualitys, func(q string) bool { return Quality(q) == "" })
		if c.Qualitys == nil {
			c.Qualitys = []string{}
		}
		if len(c.Actions) > 0 {
			caps[key] = c
		}
	}
	if len(caps) == 0 {
		return nil, errors.New("source declares no supported actions")
	}
	return caps, nil
}

func capabilityList(value goja.Value, limit int) ([]string, bool) {
	list := []string{}
	obj, ok := value.(*goja.Object)
	if !ok || obj.ClassName() != "Array" {
		return list, true
	}
	count := obj.Get("length").ToInteger()
	if count < 0 || count > int64(limit) {
		return nil, false
	}
	for index := 0; index < int(count); index++ {
		if item, ok := obj.Get(strconv.Itoa(index)).(goja.String); ok {
			list = append(list, item.String())
		}
	}
	return list, true
}

func (s *Sandbox) Close() {
	s.stop()
	s.gate <- struct{}{}
	defer func() { <-s.gate }()
	s.closed = true
	s.vm, s.handler, s.bufferFrom, s.binaryView = nil, nil, nil, nil
}

var errNoResult = errors.New("source returned no result")

type scriptException struct{ message string }

func (e scriptException) Error() string { return e.message }

func (s *Sandbox) Call(ctx context.Context, platform, action string, info any, result any) error {
	select {
	case s.gate <- struct{}{}:
	case <-ctx.Done():
		return ctx.Err()
	}
	defer func() { <-s.gate }()
	if s.closed || s.handler == nil || !slices.Contains(s.caps[platform].Actions, action) {
		return errors.New("source does not implement action")
	}
	var value goja.Value
	var promise *goja.Promise
	err := s.run(ctx, 15*time.Second, func() (func() bool, error) {
		var err error
		value, err = s.handler(goja.Undefined(), s.vm.ToValue(map[string]any{"source": platform, "action": action, "info": info}))
		if err != nil {
			return nil, err
		}
		if _, ok := value.(*goja.Object); ok {
			// Normalize both promises and thenables through the VM's Promise.resolve.
			resolve, _ := goja.AssertFunction(s.vm.Get("__promiseResolve"))
			value, err = resolve(goja.Undefined(), value)
			if err != nil {
				return nil, err
			}
			promise, _ = value.Export().(*goja.Promise)
		}
		return func() bool {
			if promise != nil {
				if promise.State() == goja.PromiseStatePending {
					return false
				}
				if promise.State() == goja.PromiseStateRejected {
					panic(errors.New(shortString(promise.Result(), 2048)))
				}
				value = promise.Result()
			}
			stringify, _ := goja.AssertFunction(s.vm.Get("__stringify"))
			encoded, err := stringify(goja.Undefined(), value)
			if err != nil {
				panic(err)
			}
			if goja.IsUndefined(encoded) {
				panic(errNoResult)
			}
			raw := encoded.String()
			if len(raw) > MaxResponse {
				panic(errors.New("script result exceeds 2 MiB"))
			}
			if err := json.Unmarshal([]byte(raw), result); err != nil {
				panic(err)
			}
			return true
		}, nil
	})
	if exception, ok := err.(*goja.Exception); ok {
		return scriptException{exception.Error()}
	}
	return err
}

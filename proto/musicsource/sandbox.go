package musicsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
	"sync"
	"time"

	"ghosthand/proto"
	"github.com/dop251/goja"
)

type Sandbox struct {
	validation bool
	vm         *goja.Runtime
	network    Network
	handler    goja.Callable
	bufferFrom goja.Callable
	binaryView goja.Callable
	jobs       chan func()
	timerJobs  chan func()
	timerWake  chan struct{}
	life       context.Context
	stopTimers context.CancelFunc
	timers     map[int]context.CancelFunc
	nextTimer  int
	pending    int
	ctx        context.Context
	mu         sync.Mutex
	closed     bool
	logs       []string
	caps       map[string]proto.MusicPlatformCaps
	alert      *proto.MusicUpdateAlert
	alertUntil time.Time
	initErr    error
}

func NewSandbox(ctx context.Context, script, env string, net Network) (*Sandbox, error) {
	program, err := compile(script)
	if err != nil {
		return nil, err
	}
	return initialize(ctx, program, script, env, net, false)
}

func initialize(ctx context.Context, program *goja.Program, script, env string, net Network, validation bool) (s *Sandbox, err error) {
	life, stopTimers := context.WithCancel(context.Background())
	s = &Sandbox{
		vm: goja.New(), network: net, validation: validation, life: life, stopTimers: stopTimers,
		timerJobs: make(chan func(), 128), timerWake: make(chan struct{}, 1), timers: make(map[int]context.CancelFunc),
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
	if err := ctx.Err(); err != nil {
		return err
	}
	vm := s.vm
	s.ctx, s.jobs, s.pending = ctx, make(chan func(), 128), 0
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
		case f := <-s.timerJobs:
			f()
		}
	}
	return nil
}

// Process timers between actions on the same serialized VM.
func (s *Sandbox) keepTimers() {
	for {
		select {
		case <-s.life.Done():
			return
		case <-s.timerWake:
			s.mu.Lock()
			if !s.closed && len(s.timerJobs) > 0 {
				err := s.run(s.life, 15*time.Second, func() (func() bool, error) {
					return func() bool { return len(s.timerJobs) == 0 && s.pending == 0 }, nil
				})
				if err != nil {
					s.log(err.Error())
				}
			}
			s.mu.Unlock()
		}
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
	s.mu.Lock()
	defer s.mu.Unlock()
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
			if call.Argument(0).String() != "request" || !ok {
				panic(vm.NewTypeError("invalid lx.on handler"))
			}
			s.handler = fn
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
	if len(s.timers) >= 64 {
		panic(s.vm.NewTypeError("too many timers"))
	}
	delay := time.Duration(max(4, min(1800000, call.Argument(1).ToInteger()))) * time.Millisecond
	repeating := call.Argument(2).ToBoolean()
	limited := s.validation && repeating
	if limited {
		delay = max(delay, 100*time.Millisecond)
	}
	args := slices.Clone(call.Arguments[min(len(call.Arguments), 3):])
	s.nextTimer++
	id := s.nextTimer
	ctx, cancel := context.WithCancel(s.life)
	s.timers[id] = cancel
	jobs := s.timerJobs
	go func() {
		ticker := time.NewTicker(delay)
		defer ticker.Stop()
		for fired := 0; ; fired++ {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
			}
			last := !repeating || limited && fired == 7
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
			select {
			case s.timerWake <- struct{}{}:
			default:
			}
			if last {
				return
			}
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
	for _, key := range sources.Keys() {
		if len(caps) >= 32 || key == "" || len(key) > 40 || strings.ContainsAny(key, " \t\r\n") {
			return nil, errors.New("invalid or excessive platform declarations")
		}
		item, ok := sources.Get(key).(*goja.Object)
		if !ok {
			return nil, fmt.Errorf("invalid platform capabilities: %s", key)
		}
		c := proto.MusicPlatformCaps{}
		_ = vm.ExportTo(item.Get("actions"), &c.Actions)
		_ = vm.ExportTo(item.Get("qualitys"), &c.Qualitys)
		if len(c.Actions) > 16 || len(c.Qualitys) > 20 {
			return nil, errors.New("excessive platform capabilities")
		}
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

func (s *Sandbox) Close() {
	s.stopTimers()
	s.mu.Lock()
	defer s.mu.Unlock()
	s.closed = true
	s.vm = nil
}

func (s *Sandbox) Call(ctx context.Context, platform, action string, info any, result any) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed || s.handler == nil || !slices.Contains(s.caps[platform].Actions, action) {
		return errors.New("source does not implement action")
	}
	var value goja.Value
	var promise *goja.Promise
	return s.run(ctx, 15*time.Second, func() (func() bool, error) {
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
				panic(errors.New("source returned no result"))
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
}

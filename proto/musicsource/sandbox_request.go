package musicsource

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"mime/multipart"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/dop251/goja"
)

func (s *Sandbox) request(call goja.FunctionCall) goja.Value {
	vm := s.vm
	cb, ok := goja.AssertFunction(call.Argument(2))
	if !ok {
		cb, ok = goja.AssertFunction(call.Argument(1))
	}
	if !ok {
		panic(vm.NewTypeError("request callback required"))
	}
	if len(s.requests) >= 32 {
		panic(vm.NewTypeError("too many HTTP requests"))
	}
	if s.draining {
		s.requests[s.nextRequest] = cb
		s.nextRequest++
		return vm.ToValue(func() {})
	}
	raw := call.Argument(0).String()
	var opts map[string]any
	var bindErr error
	if object, ok := call.Argument(1).(*goja.Object); ok {
		_ = vm.ExportTo(object, &opts)
		if body := object.Get("body"); body != nil && !goja.IsUndefined(body) && !goja.IsNull(body) {
			view, err := s.binaryView(goja.Undefined(), body)
			if err != nil {
				bindErr = err
			} else if !goja.IsNull(view) {
				if opts == nil {
					opts = map[string]any{}
				}
				opts["body"] = bytes.Clone(s.asBytes(view))
			}
		}
	}
	req, err := buildRequest(raw, opts)
	if bindErr != nil {
		err = bindErr
	}
	maxTimeout := int64(30000)
	if s.validation {
		maxTimeout = 15000
	}
	switch ms := opts["timeout"].(type) {
	case int64:
		if ms > 0 {
			maxTimeout = min(ms, maxTimeout)
		}
	case float64:
		if ms > 0 && !math.IsInf(ms, 0) {
			maxTimeout = int64(max(1, min(ms, float64(maxTimeout))))
		}
	}
	ctx, cancel := context.WithTimeout(s.ctx, time.Duration(maxTimeout)*time.Millisecond)
	jobs, operation := s.jobs, s.ctx
	redirects := requestRedirects(opts)
	id := s.nextRequest
	s.requests[id] = cb
	s.nextRequest++
	s.workers.Add(1)
	go func() {
		defer s.workers.Done()
		defer cancel()
		var response map[string]any
		var rawBody []byte
		if err == nil {
			response, rawBody, err = s.doRequest(req.WithContext(ctx), redirects)
		}
		enqueue(operation, jobs, func() {
			delete(s.requests, id)
			errValue, responseValue, body := goja.Null(), goja.Null(), goja.Null()
			if err != nil {
				errValue = vm.NewGoError(err)
			} else {
				obj := vm.NewObject()
				for key, value := range response {
					_ = obj.Set(key, value)
				}
				buffer, err := s.bufferFrom(goja.Undefined(), s.uint8(rawBody))
				if err != nil {
					panic(err)
				}
				_ = obj.Set("raw", buffer)
				responseValue, body = obj, obj.Get("body")
			}
			if _, err := cb(goja.Undefined(), errValue, responseValue, body); err != nil {
				panic(err)
			}
		})
	}()
	return vm.ToValue(cancel)
}

func buildRequest(raw string, opt map[string]any) (*http.Request, error) {
	u, err := HTTPURL(raw)
	if err != nil {
		return nil, err
	}
	method, _ := opt["method"].(string)
	method = strings.ToUpper(method)
	if method == "" {
		method = http.MethodGet
	}
	switch method {
	case "GET", "POST", "PUT", "DELETE", "HEAD", "PATCH", "OPTIONS":
	default:
		return nil, errors.New("HTTP method is blocked")
	}
	var body bytes.Buffer
	contentType := ""
	switch {
	case opt["form"] != nil:
		values := url.Values{}
		if fields, ok := opt["form"].(map[string]any); ok {
			for k, v := range fields {
				values.Set(k, fmt.Sprint(v))
			}
		}
		body.WriteString(values.Encode())
		contentType = "application/x-www-form-urlencoded"
	case opt["formData"] != nil:
		writer := multipart.NewWriter(&body)
		if fields, ok := opt["formData"].(map[string]any); ok {
			for k, v := range fields {
				_ = writer.WriteField(k, fmt.Sprint(v))
			}
		}
		_ = writer.Close()
		contentType = writer.FormDataContentType()
	case opt["body"] != nil:
		switch v := opt["body"].(type) {
		case []byte:
			body.Write(v)
		case string:
			body.WriteString(v)
		default:
			if err := json.NewEncoder(&body).Encode(v); err != nil {
				return nil, err
			}
			contentType = "application/json"
		}
	}
	if body.Len() > MaxResponse {
		return nil, errors.New("HTTP request exceeds 2 MiB")
	}
	var reader io.Reader
	if body.Len() != 0 {
		reader = &body
	}
	req, err := http.NewRequest(method, u.String(), reader)
	if err != nil {
		return nil, err
	}
	if contentType != "" {
		req.Header.Set("Content-Type", contentType)
	}
	if headers, ok := opt["headers"].(map[string]any); ok {
		for k, v := range headers {
			if v == nil || strings.EqualFold(k, "host") || strings.EqualFold(k, "accept-encoding") || strings.HasPrefix(strings.ToLower(k), "proxy-") {
				continue
			}
			req.Header.Set(k, fmt.Sprint(v))
		}
	}
	if req.Header.Get("User-Agent") == "" {
		req.Header.Set("User-Agent", browserUserAgent)
	}
	return req, nil
}

func requestRedirects(options map[string]any) int {
	if options["redirect"] == "manual" {
		return 0
	}
	switch limit := options["follow_max"].(type) {
	case int64:
		return int(max(0, min(8, limit)))
	case float64:
		if !math.IsNaN(limit) {
			return int(max(0, min(8, limit)))
		}
	}
	return 8
}

func (s *Sandbox) doRequest(req *http.Request, redirects int) (map[string]any, []byte, error) {
	res, err := s.network.client(redirects).Do(req)
	if err != nil {
		return nil, nil, requestFailure(err)
	}
	defer res.Body.Close()
	var raw []byte
	if redirects != 0 || res.StatusCode < 300 || res.StatusCode >= 400 {
		raw, err = io.ReadAll(io.LimitReader(res.Body, MaxResponse+1))
		if err != nil {
			return nil, nil, err
		}
		if len(raw) > MaxResponse {
			return nil, nil, errors.New("HTTP response exceeds 2 MiB")
		}
	}
	headers := make(map[string]string, len(res.Header))
	for k, v := range res.Header {
		headers[strings.ToLower(k)] = strings.Join(v, ", ")
	}
	var body any
	if json.Unmarshal(bytes.TrimPrefix(raw, []byte("\xef\xbb\xbf")), &body) != nil {
		body = string(raw)
	}
	return map[string]any{"statusCode": res.StatusCode, "statusMessage": http.StatusText(res.StatusCode), "headers": headers, "bytes": len(raw), "body": body, "url": res.Request.URL.String()}, raw, nil
}

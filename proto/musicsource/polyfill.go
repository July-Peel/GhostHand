package musicsource

import (
	"net/url"
	"strings"
)

func parseURL(raw, base string) (map[string]string, error) {
	u, err := url.Parse(raw)
	if err != nil {
		return nil, err
	}
	if base != "" {
		b, err := url.Parse(base)
		if err != nil {
			return nil, err
		}
		u = b.ResolveReference(u)
	}
	if !u.IsAbs() {
		return nil, &url.Error{Op: "parse", URL: raw, Err: url.InvalidHostError(u.Host)}
	}
	search, hash, origin := "", "", "null"
	if u.RawQuery != "" || u.ForceQuery {
		search = "?" + u.RawQuery
	}
	if u.Fragment != "" {
		hash = "#" + u.EscapedFragment()
	}
	if u.Host != "" {
		origin = u.Scheme + "://" + u.Host
	}
	pathname := u.EscapedPath()
	if pathname == "" && u.Host != "" {
		pathname = "/"
	}
	username, password := "", ""
	if u.User != nil {
		username = u.User.Username()
		password, _ = u.User.Password()
	}
	return map[string]string{"href": u.String(), "origin": origin, "protocol": u.Scheme + ":", "host": u.Host, "hostname": u.Hostname(), "port": u.Port(), "pathname": pathname, "search": search, "hash": hash, "username": username, "password": password}, nil
}

func parseParams(text string) [][]string {
	out := [][]string{}
	for _, pair := range strings.Split(strings.TrimPrefix(text, "?"), "&") {
		if pair == "" {
			continue
		}
		k, v, _ := strings.Cut(pair, "=")
		key, err := url.QueryUnescape(k)
		if err != nil {
			key = k
		}
		value, err := url.QueryUnescape(v)
		if err != nil {
			value = v
		}
		out = append(out, []string{key, value})
	}
	return out
}

func escapeParam(v string) string {
	return strings.ReplaceAll(strings.ReplaceAll(url.QueryEscape(v), "%2A", "*"), "~", "%7E")
}

const polyfill = `
(() => {
  const RawArrayBuffer = globalThis.ArrayBuffer
  const RawUint8Array = globalThis.Uint8Array
  for (const name of ['ArrayBuffer','Uint8Array','Uint8ClampedArray','Int8Array','Uint16Array','Int16Array','Uint32Array','Int32Array','Float32Array','Float64Array','BigInt64Array','BigUint64Array']) {
    const ctor = globalThis[name]
    if (!ctor) continue
    const limit = 2097152 / (ctor.BYTES_PER_ELEMENT || 1)
    globalThis[name] = new Proxy(ctor, {construct(target, args, receiver) {
      if ((typeof args[0] === 'number' && args[0] > limit) ||
          (args[0] && typeof args[0] === 'object' && args[0].length > limit)) throw new RangeError('Buffer too large')
      return Reflect.construct(target, args, receiver)
    }})
  }
  globalThis.__promiseResolve = Promise.resolve.bind(Promise)
  globalThis.__stringify = JSON.stringify.bind(JSON)
  if (!globalThis.AggregateError) {
    function AggregateError(errors, message) {
      const err = new Error(message)
      err.name = 'AggregateError'
      err.errors = Array.from(errors)
      Object.setPrototypeOf(err, AggregateError.prototype)
      return err
    }
    Object.setPrototypeOf(AggregateError.prototype, Error.prototype)
    globalThis.AggregateError = AggregateError
  }
  if (!Promise.any) Promise.any = iterable => new Promise((resolve, reject) => {
    const values = Array.from(iterable), errors = new Array(values.length)
    let remaining = values.length
    if (!remaining) reject(new AggregateError(errors, 'All promises were rejected'))
    values.forEach((value, i) => Promise.resolve(value).then(resolve, error => {
      errors[i] = error
      if (!--remaining) reject(new AggregateError(errors, 'All promises were rejected'))
    }))
  })
  if (!Object.hasOwn) Object.hasOwn = (obj, key) => Object.prototype.hasOwnProperty.call(obj, key)
  if (!Array.prototype.at) Array.prototype.at = function(i) { i = Math.trunc(i) || 0; return this[i < 0 ? this.length + i : i] }
  if (!String.prototype.replaceAll) String.prototype.replaceAll = function(from, to) {
    if (from instanceof RegExp) { if (!from.global) throw new TypeError('Expected global RegExp'); return this.replace(from, to) }
    const escaped = String(from).replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    return this.replace(new RegExp(escaped, 'g'), to)
  }
  globalThis.queueMicrotask = fn => { Promise.resolve().then(fn) }
  globalThis.setTimeout = (fn, delay, ...args) => __timeout(fn, delay, false, ...args)
  globalThis.setInterval = (fn, delay, ...args) => __timeout(fn, delay, true, ...args)
  globalThis.clearTimeout = globalThis.clearInterval = __clearTimeout
  const consoleText = value => {
    if (typeof value === 'string') return value
    try { return JSON.stringify(value) ?? String(value) } catch (_) { return '[unprintable value]' }
  }
  const log = (level, args) => __log(level + ': ' + args.map(consoleText).join(' '))
  const consoleAPI = Object.fromEntries(
    ['log','info','warn','error','debug','group','groupCollapsed','table','dir','trace']
      .map(level => [level, (...args) => log(level, args)])
  )
  for (const method of ['groupEnd','time','timeEnd','timeLog','count','countReset','clear']) {
    consoleAPI[method] = () => {}
  }
  consoleAPI.assert = (condition, ...args) => {
    if (!condition) log('assert', args.length ? args : ['Assertion failed'])
  }
  globalThis.console = consoleAPI
  function Buffer(value, encoding) {
    if (typeof value === 'string') value = __decode(value, encoding || 'utf8')
    if (value && value.type === 'Buffer') value = value.data
    if (typeof value === 'number' && value > 2097152) throw new RangeError('Buffer too large')
    if (value && typeof value === 'object' && value.length > 2097152) throw new RangeError('Buffer too large')
    const buf = new Uint8Array(value)
    Object.setPrototypeOf(buf, Buffer.prototype)
    return buf
  }
  Object.setPrototypeOf(Buffer.prototype, RawUint8Array.prototype)
  Object.setPrototypeOf(Buffer, RawUint8Array)
  Buffer.prototype.toString = function(encoding, start, end) {
    return __encode(this.subarray(start || 0, end === undefined ? this.length : end), encoding || 'utf8')
  }
  Buffer.from = function(value, encoding) {
    if (typeof value === 'string') value = __decode(value, encoding || 'utf8')
    if (value && value.type === 'Buffer') value = value.data
    if (value instanceof RawArrayBuffer) return Buffer(value)
    if (value && value.length > 2097152) throw new RangeError('Buffer too large')
    return Buffer(value)
  }
  Buffer.alloc = function(length, fill) {
    if (length > 2097152) throw new RangeError('Buffer too large')
    const buf = Buffer(length)
    if (fill !== undefined) buf.fill(fill)
    return buf
  }
  Buffer.concat = function(values, length) {
    if (length === undefined) length = values.reduce((n, v) => n + v.length, 0)
    const result = Buffer.alloc(length)
    let i = 0
    for (const value of values) {
      result.set(value.subarray(0, length - i), i)
      i += value.length
      if (i >= length) break
    }
    return result
  }
  Buffer.isBuffer = function(value) { return value instanceof Buffer }
  globalThis.Buffer = Buffer
  globalThis.atob = s => __encode(__decode(String(s), 'base64'), 'latin1')
  globalThis.btoa = s => __encode(__decode(String(s), 'latin1'), 'base64')
  function TextEncoder() {}
  TextEncoder.prototype.encode = function(s) { return __decode(String(s === undefined ? '' : s), 'utf8') }
  function TextDecoder() {}
  TextDecoder.prototype.decode = function(b) { return __encode(b === undefined ? new Uint8Array() : b, 'utf8') }
  globalThis.TextEncoder = TextEncoder
  globalThis.TextDecoder = TextDecoder
  function URLSearchParams(init) {
    if (init === undefined) init = ''
    this.items = typeof init === 'string' ? Array.from(__params(init), pair => Array.from(pair)) :
      init[Symbol.iterator] ? Array.from(init, pair => Array.from(pair, String)) : Object.entries(init).map(([k,v]) => [k, String(v)])
  }
  URLSearchParams.prototype.append = function(k, v) { this.items.push([String(k), String(v)]); this._changed?.() }
  URLSearchParams.prototype.set = function(k, v) {
    k = String(k); v = String(v)
    const i = this.items.findIndex(p => p[0] === k)
    if (i < 0) this.items.push([k,v])
    else { this.items[i][1] = v; this.items = this.items.filter((p,j) => p[0] !== k || j === i) }
    this._changed?.()
  }
  URLSearchParams.prototype.delete = function(k) { this.items = this.items.filter(p => p[0] !== String(k)); this._changed?.() }
  URLSearchParams.prototype.get = function(k) { return this.items.find(p => p[0] === String(k))?.[1] ?? null }
  URLSearchParams.prototype.getAll = function(k) { return this.items.filter(p => p[0] === String(k)).map(p => p[1]) }
  URLSearchParams.prototype.has = function(k) { return this.get(k) !== null }
  URLSearchParams.prototype.sort = function() { this.items.sort((a,b) => a[0]<b[0] ? -1 : a[0]>b[0] ? 1 : 0); this._changed?.() }
  URLSearchParams.prototype.entries = function() { return this.items[Symbol.iterator]() }
  URLSearchParams.prototype.keys = function() { return this.items.map(p => p[0])[Symbol.iterator]() }
  URLSearchParams.prototype.values = function() { return this.items.map(p => p[1])[Symbol.iterator]() }
  URLSearchParams.prototype[Symbol.iterator] = function() { return this.entries() }
  URLSearchParams.prototype.forEach = function(f, self) { for (const [k,v] of this.items) f.call(self,v,k,this) }
  URLSearchParams.prototype.toString = function() { return this.items.map(([k,v]) => __escapeParam(k) + '=' + __escapeParam(v)).join('&') }
  globalThis.URLSearchParams = URLSearchParams
  function URL(input, base) {
    Object.assign(this, __parseURL(String(input), String(base === undefined ? '' : base)))
    this.searchParams = new URLSearchParams(this.search)
    this.searchParams._changed = () => {
      const query = this.searchParams.toString()
      this.search = query ? '?' + query : ''
      this.href = this.href.split(/[?#]/)[0] + this.search + this.hash
    }
  }
  URL.prototype.toString = function() { return this.href }
  URL.prototype.toJSON = function() { return this.href }
  globalThis.URL = URL
  globalThis.fetch = (url, options = {}) => new Promise((resolve, reject) => {
    lx.request(String(url), options, (err, res) => {
      if (err) { reject(err); return }
      resolve({
        url: res.url, ok: res.statusCode >= 200 && res.statusCode < 300,
        status: res.statusCode, statusText: res.statusMessage,
        headers: {get: name => res.headers[String(name).toLowerCase()] ?? null},
        json: async () => JSON.parse(__encode(res.raw,'utf8')),
        text: async () => __encode(res.raw,'utf8'),
        arrayBuffer: async () => res.raw.buffer,
      })
    })
  })
  lx.utils = {
    buffer: {from: Buffer.from.bind(Buffer), bufToString: (value, encoding = 'utf8') => __encode(value, encoding)},
    crypto: {
      aesEncrypt: (data, mode, key, iv) => Buffer.from(__aes(data, mode, key, iv)),
      rsaEncrypt: (data, key) => Buffer.from(__rsa(data, key)),
      randomBytes: n => Buffer.from(__random(n)),
      md5: __md5,
    },
    zlib: {
      inflate: async data => Buffer.from(__zlib(data, false)),
      deflate: async data => Buffer.from(__zlib(data, true)),
    },
  }
})()
`

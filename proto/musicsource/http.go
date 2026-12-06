package musicsource

import (
	"bufio"
	"context"
	"crypto/tls"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"

	"ghosthand/proto/internal/httppool"
)

const MaxResponse = 2 << 20
const browserUserAgent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"

type Network struct {
	AllowedHosts     []string
	ProxyURL         string
	SystemProxy      bool
	AllowFakeIP      bool
	catalogTransport http.RoundTripper
}

func NetworkFromEnvironment() Network {
	fakeIP, _ := strconv.ParseBool(os.Getenv("GH_MUSIC_ALLOW_FAKE_IP"))
	systemProxy, _ := strconv.ParseBool(os.Getenv("GH_MUSIC_USE_SYSTEM_PROXY"))
	return Network{
		AllowedHosts: strings.FieldsFunc(os.Getenv("GH_MUSIC_ALLOWED_HOSTS"), func(r rune) bool { return r == ',' || r == ' ' }),
		ProxyURL:     os.Getenv("GH_MUSIC_PROXY_URL"),
		AllowFakeIP:  fakeIP,
		SystemProxy:  systemProxy,
	}
}

func (n Network) allowed(host string) bool {
	for _, h := range n.AllowedHosts {
		if strings.EqualFold(strings.TrimSuffix(h, "."), strings.TrimSuffix(host, ".")) {
			return true
		}
	}
	return false
}

var fakeIP = netip.MustParsePrefix("198.18.0.0/15")
var blocked = []netip.Prefix{
	netip.MustParsePrefix("100.64.0.0/10"), netip.MustParsePrefix("192.0.0.0/24"),
	fakeIP, netip.MustParsePrefix("::/96"),
	netip.MustParsePrefix("64:ff9b::/96"), netip.MustParsePrefix("2002::/16"),
}

func public(ip netip.Addr) bool {
	ip = ip.Unmap()
	if !ip.IsGlobalUnicast() || ip.IsPrivate() || ip.IsLoopback() || ip.IsLinkLocalUnicast() {
		return false
	}
	for _, prefix := range blocked {
		if prefix.Contains(ip) {
			return false
		}
	}
	return true
}

func HTTPURL(raw string) (*url.URL, error) {
	u, err := url.Parse(raw)
	if err != nil || len(raw) > 2048 || u.Hostname() == "" || u.User != nil || (u.Scheme != "http" && u.Scheme != "https") {
		return nil, errors.New("invalid HTTP URL")
	}
	return u, nil
}

func requestFailure(err error) error {
	var requestErr *url.Error
	if errors.As(err, &requestErr) {
		return fmt.Errorf("%s: %w", requestErr.Op, requestErr.Err)
	}
	return err
}

func (n Network) addresses(ctx context.Context, host string) ([]netip.Addr, error) {
	addresses, err := net.DefaultResolver.LookupNetIP(ctx, "ip", host)
	if err != nil {
		return nil, err
	}
	if len(addresses) == 0 {
		return nil, errors.New("host has no addresses")
	}
	if !n.allowed(host) {
		addresses = slices.DeleteFunc(addresses, func(addr netip.Addr) bool {
			return !public(addr) && !(n.AllowFakeIP && fakeIP.Contains(addr.Unmap()))
		})
	}
	if len(addresses) == 0 {
		return nil, errors.New("network destination is blocked")
	}
	slices.SortStableFunc(addresses, func(a, b netip.Addr) int {
		if a.Unmap().Is4() == b.Unmap().Is4() {
			return 0
		}
		if a.Unmap().Is4() {
			return -1
		}
		return 1
	})
	return addresses, nil
}

func (n Network) Client() *http.Client {
	return n.client(8)
}

func (n Network) client(redirects int) *http.Client {
	var roundTripper http.RoundTripper = n.transport()
	if n.ProxyURL == "" && n.SystemProxy {
		direct := roundTripper
		roundTripper = roundTripFunc(func(req *http.Request) (*http.Response, error) {
			proxy, err := http.ProxyFromEnvironment(req)
			if err != nil {
				return nil, err
			}
			if proxy == nil {
				return direct.RoundTrip(req)
			}
			config := n
			config.ProxyURL = proxy.String()
			return config.transport().RoundTrip(req)
		})
	}
	return &http.Client{Transport: roundTripper, CheckRedirect: func(req *http.Request, previous []*http.Request) error {
		if redirects == 0 {
			return http.ErrUseLastResponse
		}
		if len(previous) > redirects {
			return errors.New("too many redirects")
		}
		_, err := HTTPURL(req.URL.String())
		if err == nil && strings.Contains(strings.ToLower(req.URL.Path), "/nf/resource/") {
			return fmt.Errorf("%w: trial URL detected", errTrialAudio)
		}
		return err
	}}
}

type networkTransportKey struct {
	proxy, allowedHosts string
	fakeIP              bool
}

var musicTransports httppool.Pool[networkTransportKey]

func CloseIdleConnections() { musicTransports.CloseIdleConnections() }

func (n Network) transport() *http.Transport {
	key := networkTransportKey{n.ProxyURL, fmt.Sprintf("%q", n.AllowedHosts), n.AllowFakeIP}
	// Copy the allowlist so subsequent changes to the caller's slice cannot
	// change the policy of an existing transport.
	n.AllowedHosts = slices.Clone(n.AllowedHosts)
	n.catalogTransport = nil
	return musicTransports.Get(key, func(transport *http.Transport) {
		transport.Proxy = nil
		transport.ResponseHeaderTimeout = 12 * time.Second
		var proxy *url.URL
		var proxyErr error
		if n.ProxyURL != "" {
			proxy, proxyErr = parseProxyURL(n.ProxyURL)
		}
		dialer := net.Dialer{Timeout: 3 * time.Second}
		transport.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
			if proxyErr != nil {
				return nil, proxyErr
			}
			host, port, err := net.SplitHostPort(address)
			if err != nil {
				return nil, err
			}
			if proxy != nil && n.allowed(host) {
				return dialProxy(ctx, dialer, proxy, address)
			}
			addresses, err := n.addresses(ctx, host)
			if err != nil {
				return nil, err
			}
			var firstErr error
			for _, ip := range addresses {
				target := net.JoinHostPort(ip.String(), port)
				var conn net.Conn
				var err error
				if proxy != nil {
					// Pin the CONNECT destination while HTTP Host and TLS SNI
					// continue to use the original URL's hostname.
					if n.AllowFakeIP && fakeIP.Contains(ip.Unmap()) {
						target = address
					}
					conn, err = dialProxy(ctx, dialer, proxy, target)
				} else {
					conn, err = dialer.DialContext(ctx, network, target)
				}
				if err == nil {
					return conn, nil
				}
				if firstErr == nil {
					firstErr = err
				}
				if ctx.Err() != nil {
					break
				}
			}
			return nil, fmt.Errorf("could not connect to %s: %w", host, firstErr)
		}
	})
}

type roundTripFunc func(*http.Request) (*http.Response, error)

func (f roundTripFunc) RoundTrip(req *http.Request) (*http.Response, error) { return f(req) }

func ValidateProxyURL(raw string) error {
	_, err := parseProxyURL(raw)
	return err
}

func parseProxyURL(raw string) (*url.URL, error) {
	u, err := url.Parse(raw)
	if err != nil || len(raw) > 2048 || u.Hostname() == "" || (u.Scheme != "http" && u.Scheme != "https") ||
		(u.Path != "" && u.Path != "/") || u.RawQuery != "" || u.ForceQuery || u.Fragment != "" {
		return nil, errors.New("invalid music proxy URL")
	}
	return u, nil
}

func dialProxy(ctx context.Context, dialer net.Dialer, proxy *url.URL, target string) (net.Conn, error) {
	port := proxy.Port()
	if port == "" {
		port = "80"
		if proxy.Scheme == "https" {
			port = "443"
		}
	}
	ctx, cancel := context.WithTimeout(ctx, 8*time.Second)
	defer cancel()
	conn, err := dialer.DialContext(ctx, "tcp", net.JoinHostPort(proxy.Hostname(), port))
	if err != nil {
		return nil, err
	}
	if until, ok := ctx.Deadline(); ok {
		_ = conn.SetDeadline(until)
	}
	if proxy.Scheme == "https" {
		secure := tls.Client(conn, &tls.Config{ServerName: proxy.Hostname(), MinVersion: tls.VersionTLS12})
		if err := secure.HandshakeContext(ctx); err != nil {
			conn.Close()
			return nil, err
		}
		conn = secure
	}
	authorization := ""
	if proxy.User != nil {
		password, _ := proxy.User.Password()
		credentials := base64.StdEncoding.EncodeToString([]byte(proxy.User.Username() + ":" + password))
		authorization = "Proxy-Authorization: Basic " + credentials + "\r\n"
	}
	if _, err := fmt.Fprintf(conn, "CONNECT %s HTTP/1.1\r\nHost: %s\r\n%s\r\n", target, target, authorization); err != nil {
		conn.Close()
		return nil, err
	}
	reader := bufio.NewReader(conn)
	response, err := http.ReadResponse(reader, &http.Request{Method: http.MethodConnect})
	if err != nil {
		conn.Close()
		return nil, err
	}
	if response.StatusCode != http.StatusOK {
		conn.Close()
		return nil, fmt.Errorf("music proxy HTTP %d", response.StatusCode)
	}
	if reader.Buffered() != 0 {
		conn.Close()
		return nil, errors.New("unexpected data from music proxy")
	}
	_ = conn.SetDeadline(time.Time{})
	return conn, nil
}

type Audio struct {
	Body   io.ReadCloser
	Size   int64
	Format string
	MIME   string
	Status int
}

func AudioFormat(b []byte) (string, string) {
	if len(b) < 12 {
		return "", ""
	}
	switch {
	case string(b[:4]) == "fLaC":
		return "flac", "audio/flac"
	case string(b[:4]) == "OggS":
		return "ogg", "audio/ogg"
	case string(b[:4]) == "RIFF" && string(b[8:12]) == "WAVE":
		return "wav", "audio/wav"
	case string(b[4:8]) == "ftyp":
		return "m4a", "audio/mp4"
	case b[0] == 0xff && b[1]&0xf6 == 0xf0:
		return "aac", "audio/aac"
	case string(b[:3]) == "ID3" || (b[0] == 0xff && b[1]&0xe0 == 0xe0 && b[1]&6 != 0 && b[2]&0xf0 != 0xf0):
		return "mp3", "audio/mpeg"
	}
	return "", ""
}

type audioReader struct {
	*bufio.Reader
	io.Closer
}

func (n Network) OpenAudio(ctx context.Context, raw, platform string, probe bool) (Audio, error) {
	u, err := HTTPURL(raw)
	if err != nil {
		return Audio{}, err
	}
	if isTrialOrPlaceholderURL(u) {
		return Audio{}, fmt.Errorf("%w: trial URL detected", errTrialAudio)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u.String(), nil)
	if err != nil {
		return Audio{}, err
	}
	req.Header.Set("Accept-Encoding", "identity")
	req.Header.Set("User-Agent", browserUserAgent)
	if origin := map[string]string{"wy": "https://music.163.com/", "tx": "https://y.qq.com/", "kw": "https://www.kuwo.cn/", "kg": "https://www.kugou.com/", "mg": "https://music.migu.cn/"}[platform]; origin != "" {
		req.Header.Set("Referer", origin)
	}
	if probe {
		req.Header.Set("Range", "bytes=0-65535")
	}
	client := n.client(3)
	redirect := client.CheckRedirect
	client.CheckRedirect = func(req *http.Request, previous []*http.Request) error {
		if isTrialOrPlaceholderURL(req.URL) {
			return fmt.Errorf("%w: trial URL detected", errTrialAudio)
		}
		return redirect(req, previous)
	}
	res, err := client.Do(req)
	if err != nil {
		return Audio{}, requestFailure(err)
	}
	if res.StatusCode == http.StatusForbidden && req.Header.Get("Referer") != "" {
		res.Body.Close()
		req = req.Clone(ctx)
		req.Header.Del("Referer")
		res, err = client.Do(req)
		if err != nil {
			return Audio{Status: http.StatusForbidden}, requestFailure(err)
		}
	}
	result := Audio{Status: res.StatusCode}
	fail := func(err error) (Audio, error) { res.Body.Close(); return result, err }
	if res.StatusCode != 200 && res.StatusCode != 206 {
		return fail(fmt.Errorf("upstream returned HTTP %d", res.StatusCode))
	}
	ct := strings.ToLower(res.Header.Get("Content-Type"))
	if strings.HasPrefix(ct, "text/") || strings.Contains(ct, "json") {
		return fail(errors.New("upstream returned text"))
	}
	bodySize := res.ContentLength
	size := bodySize
	if res.StatusCode == 206 {
		rangeValue, units := strings.CutPrefix(res.Header.Get("Content-Range"), "bytes ")
		start, tail, ok := strings.Cut(rangeValue, "-")
		end, total, hasTotal := strings.Cut(tail, "/")
		last, endErr := strconv.ParseInt(end, 10, 64)
		var sizeErr error
		rejectRange := last < 0 || last == math.MaxInt64 || bodySize >= 0 && last+1 != bodySize
		if total == "*" {
			size = -1
		} else {
			size, sizeErr = strconv.ParseInt(total, 10, 64)
			rejectRange = rejectRange || sizeErr != nil || last >= size || (!probe && last+1 != size)
		}
		if !units || !ok || !hasTotal || start != "0" || endErr != nil || rejectRange {
			return fail(fmt.Errorf("%w: invalid or incomplete upstream range", errTrialAudio))
		}
		bodySize = last + 1
		if size < 0 {
			if probe && platform == "kw" && bodySize > 32<<10 {
				res.Body.Close()
				return n.OpenAudio(ctx, raw, platform, false)
			}
			if !probe {
				return fail(fmt.Errorf("%w: upstream range does not specify the complete audio size", errTrialAudio))
			}
		}
	}
	const minAudio = 32 << 10
	const probeBytes = 64 << 10
	const placeholderSize = 181521
	if size >= 0 && (size <= minAudio || size == placeholderSize) {
		return fail(fmt.Errorf("%w: invalid audio length %d", errTrialAudio, size))
	}
	count := int64(probeBytes)
	if size < 0 && (!probe || platform == "kw") && res.StatusCode == http.StatusOK {
		count = placeholderSize + 1
	}
	if size >= 0 {
		count = min(count, size)
	}
	if bodySize >= 0 {
		count = min(count, bodySize)
	}
	prefix := bufio.NewReaderSize(res.Body, int(count))
	b, err := prefix.Peek(int(count))
	if bodySize >= 0 && (errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF)) {
		return fail(fmt.Errorf("%w: truncated audio header", errTrialAudio))
	}
	if err != nil && (bodySize >= 0 || !errors.Is(err, io.EOF)) {
		return fail(err)
	}
	if size < 0 && len(b) <= minAudio {
		return fail(fmt.Errorf("%w: invalid audio length %d", errTrialAudio, len(b)))
	}
	if size < 0 && errors.Is(err, io.EOF) {
		size = int64(len(b))
		if size == placeholderSize {
			return fail(fmt.Errorf("%w: placeholder audio length %d", errTrialAudio, size))
		}
	}
	result.Format, result.MIME = AudioFormat(b)
	if result.Format == "" {
		return fail(errors.New("unrecognized audio header"))
	}
	result.Size = size
	result.Body = audioReader{prefix, res.Body}
	return result, nil
}

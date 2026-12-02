package musicsource

import (
	"bufio"
	"context"
	"crypto/tls"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"strconv"
	"strings"
	"time"
)

const MaxResponse = 2 << 20

type Network struct {
	AllowedHosts []string
	ProxyURL     string
}

func (n Network) allowed(host string) bool {
	for _, h := range n.AllowedHosts {
		if strings.EqualFold(strings.TrimSuffix(h, "."), strings.TrimSuffix(host, ".")) {
			return true
		}
	}
	return false
}

var blocked = []netip.Prefix{
	netip.MustParsePrefix("100.64.0.0/10"), netip.MustParsePrefix("192.0.0.0/24"),
	netip.MustParsePrefix("198.18.0.0/15"), netip.MustParsePrefix("::/96"),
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

func (n Network) addresses(ctx context.Context, host string) ([]netip.Addr, error) {
	addresses, err := net.DefaultResolver.LookupNetIP(ctx, "ip", host)
	if err != nil {
		return nil, err
	}
	if len(addresses) == 0 {
		return nil, errors.New("host has no addresses")
	}
	for _, addr := range addresses {
		if !n.allowed(host) && !public(addr) {
			return nil, errors.New("network destination is blocked")
		}
	}
	return addresses, nil
}

func (n Network) Client() *http.Client {
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	transport.DisableKeepAlives = true
	transport.ResponseHeaderTimeout = 12 * time.Second
	var proxy *url.URL
	var proxyErr error
	if n.ProxyURL != "" {
		proxy,proxyErr=parseProxyURL(n.ProxyURL)
	}
	dialer := net.Dialer{Timeout: 8 * time.Second}
	transport.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
		if proxyErr!=nil{return nil,proxyErr}
		host, port, err := net.SplitHostPort(address)
		if err != nil {
			return nil, err
		}
		addresses, err := n.addresses(ctx, host)
		if err != nil {
			return nil, err
		}
		for _, ip := range addresses {
			target := net.JoinHostPort(ip.String(), port)
			var conn net.Conn
			var err error
			if proxy != nil {
				conn, err = dialProxy(ctx, dialer, proxy, target)
			} else {
				conn, err = dialer.DialContext(ctx, network, target)
			}
			if err == nil {
				return conn, nil
			}
		}
		return nil, fmt.Errorf("could not connect to %s", host)
	}
	return &http.Client{Transport: transport, CheckRedirect: func(req *http.Request, previous []*http.Request) error {
		if len(previous) > 3 {
			return errors.New("too many redirects")
		}
		_, err := HTTPURL(req.URL.String())
		if err == nil && strings.Contains(strings.ToLower(req.URL.Path), "/nf/resource/") {
			return errors.New("placeholder audio URL")
		}
		return err
	}}
}

func parseProxyURL(raw string)(*url.URL,error){
	u,err:=url.Parse(raw)
	if err!=nil||len(raw)>2048||u.Hostname()==""||(u.Scheme!="http"&&u.Scheme!="https")||
		(u.Path!=""&&u.Path!="/")||u.RawQuery!=""||u.ForceQuery||u.Fragment!=""{
		return nil,errors.New("invalid music proxy URL")
	}
	return u,nil
}

// A configured proxy receives the vetted IP. The request keeps the original host and TLS SNI.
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
	authorization:=""
	if proxy.User!=nil{
		password,_:=proxy.User.Password()
		credentials:=base64.StdEncoding.EncodeToString([]byte(proxy.User.Username()+":"+password))
		authorization="Proxy-Authorization: Basic "+credentials+"\r\n"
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
	if strings.Contains(strings.ToLower(u.Path), "/nf/resource/") {
		return Audio{}, errors.New("placeholder audio URL")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u.String(), nil)
	if err != nil {
		return Audio{}, err
	}
	req.Header.Set("Accept-Encoding", "identity")
	req.Header.Set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36")
	if origin := map[string]string{"wy": "https://music.163.com/", "tx": "https://y.qq.com/", "kw": "https://www.kuwo.cn/", "kg": "https://www.kugou.com/", "mg": "https://music.migu.cn/"}[platform]; origin != "" {
		req.Header.Set("Referer", origin)
	}
	if probe {
		req.Header.Set("Range", "bytes=0-65535")
	}
	res, err := n.Client().Do(req)
	if err != nil {
		return Audio{}, err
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
	size := res.ContentLength
	if res.StatusCode == 206 {
		rangeValue, units := strings.CutPrefix(res.Header.Get("Content-Range"), "bytes ")
		start, tail, ok := strings.Cut(rangeValue, "-")
		end, total, hasTotal := strings.Cut(tail, "/")
		size, _ = strconv.ParseInt(total, 10, 64)
		last, _ := strconv.ParseInt(end, 10, 64)
		if !units || !ok || !hasTotal || start != "0" || last < 0 || last >= size || (!probe && last+1 != size) {
			return fail(errors.New("invalid or incomplete upstream range"))
		}
	}
	if size <= 32<<10 || size == 181521 {
		return fail(fmt.Errorf("invalid audio length %d", size))
	}
	prefix := bufio.NewReaderSize(res.Body, 64<<10)
	count := int(min(size, 64<<10))
	if res.ContentLength > 0 {
		count = min(count, int(res.ContentLength))
	}
	b, err := prefix.Peek(count)
	if err != nil {
		return fail(err)
	}
	result.Format, result.MIME = AudioFormat(b)
	if result.Format == "" {
		return fail(errors.New("unrecognized audio header"))
	}
	result.Size = size
	result.Body = audioReader{prefix, res.Body}
	return result, nil
}

package httppool

import (
	"net/http"
	"sync"
	"time"
)

// Pool bounds the number of retained transport configurations.
type Pool[K comparable] struct {
	mu         sync.Mutex
	transports map[K]*http.Transport
}

func (p *Pool[K]) Get(key K, configure func(*http.Transport)) *http.Transport {
	p.mu.Lock()
	defer p.mu.Unlock()
	if t := p.transports[key]; t != nil {
		return t
	}
	if p.transports == nil {
		p.transports = make(map[K]*http.Transport)
	}
	if len(p.transports) >= 8 {
		for old, t := range p.transports {
			t.CloseIdleConnections()
			delete(p.transports, old)
			break
		}
	}
	t := http.DefaultTransport.(*http.Transport).Clone()
	t.DisableKeepAlives = false
	t.MaxIdleConns = 8
	t.MaxIdleConnsPerHost = 2
	t.IdleConnTimeout = 15 * time.Second
	configure(t)
	p.transports[key] = t
	return t
}

func (p *Pool[K]) CloseIdleConnections() {
	p.mu.Lock()
	defer p.mu.Unlock()
	for _, t := range p.transports {
		t.CloseIdleConnections()
	}
}

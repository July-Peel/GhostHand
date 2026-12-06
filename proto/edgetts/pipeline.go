package edgetts

import (
	"context"
	"sync"
)

type pendingChunk struct {
	ready  chan struct{}
	cancel context.CancelFunc
	chunk  Chunk
	err    error
}
type Pipeline struct {
	ctx     context.Context
	cancel  context.CancelFunc
	texts   []string
	synth   func(context.Context, string) (Chunk, error)
	mu      sync.Mutex
	slots   chan struct{}
	pending map[int]*pendingChunk
}

func NewPipeline(ctx context.Context, texts []string, synth func(context.Context, string) (Chunk, error)) *Pipeline {
	ctx, cancel := context.WithCancel(ctx)
	return &Pipeline{ctx: ctx, cancel: cancel, texts: texts, synth: synth, slots: make(chan struct{}, 2), pending: make(map[int]*pendingChunk)}
}
func (p *Pipeline) Close() {
	p.cancel()
	p.mu.Lock()
	defer p.mu.Unlock()
	clear(p.pending)
}

func (p *Pipeline) Invalidate(index int) {
	p.mu.Lock()
	defer p.mu.Unlock()
	for _, i := range []int{index, index + 1} {
		if c := p.pending[i]; c != nil {
			c.cancel()
			delete(p.pending, i)
		}
	}
}

func (p *Pipeline) work(index int) *pendingChunk {
	if result := p.pending[index]; result != nil {
		return result
	}
	ctx, cancel := context.WithCancel(p.ctx)
	result := &pendingChunk{ready: make(chan struct{}), cancel: cancel}
	p.pending[index] = result
	go func() {
		defer close(result.ready)
		defer cancel()
		select {
		case <-ctx.Done():
			result.err = ctx.Err()
			return
		case p.slots <- struct{}{}:
		}
		defer func() { <-p.slots }()
		result.chunk, result.err = p.synth(ctx, p.texts[index])
	}()
	return result
}
func (p *Pipeline) Read(ctx context.Context, index int) (Chunk, error) {
	if index < 0 || index >= len(p.texts) {
		return Chunk{}, context.Canceled
	}
	p.mu.Lock()
	if err := p.ctx.Err(); err != nil {
		p.mu.Unlock()
		return Chunk{}, err
	}
	for n := range p.pending {
		if n < index-1 || n > index+1 {
			p.pending[n].cancel()
			delete(p.pending, n)
		}
	}
	result := p.work(index)
	if index+1 < len(p.texts) {
		p.work(index + 1)
	}
	p.mu.Unlock()
	select {
	case <-ctx.Done():
		return Chunk{}, ctx.Err()
	case <-p.ctx.Done():
		return Chunk{}, p.ctx.Err()
	case <-result.ready:
		return result.chunk, result.err
	}
}

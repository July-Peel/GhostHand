package db

import (
	"context"
	"database/sql"
	_ "embed"
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"

	_ "modernc.org/sqlite"
)

//go:embed schema.sql
var schema string

//go:embed settings.sql
var settingsSchema string

//go:embed m2.sql
var m2Schema string

//go:embed m3.sql
var m3Schema string

//go:embed m35.sql
var m35Schema string

//go:embed m45.sql
var m45Schema string

//go:embed m46.sql
var m46Schema string

//go:embed m47.sql
var m47Schema string

//go:embed m48.sql
var m48Schema string

//go:embed m49.sql
var m49Schema string

//go:embed m50.sql
var m50Schema string

//go:embed m51.sql
var m51Schema string

//go:embed m52.sql
var m52Schema string

//go:embed m53.sql
var m53Schema string

//go:embed m54.sql
var m54Schema string

type Mutation func(*sql.Tx) error

type writeRequest struct {
	ctx    context.Context
	mutate Mutation
	result chan error
}

type Store struct {
	*sql.DB
	writer    *sql.DB
	writes    chan writeRequest
	stop      chan struct{}
	done      chan struct{}
	mu        sync.Mutex
	writeGate sync.RWMutex
	changed   chan struct{}
	closeOnce sync.Once
	closeErr  error
}

func Open(ctx context.Context, dir string) (*Store, error) {
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, err
	}
	path, err := filepath.Abs(filepath.Join(dir, "ghosthand.db"))
	if err != nil {
		return nil, err
	}
	path = filepath.ToSlash(path)
	if !strings.HasPrefix(path, "/") {
		path = "/" + path
	}
	uri := url.URL{
		Scheme: "file", Path: path,
		RawQuery: "_pragma=busy_timeout%285000%29&_pragma=foreign_keys%28ON%29",
	}
	writer, err := sql.Open("sqlite", uri.String())
	if err != nil {
		return nil, err
	}
	writer.SetMaxOpenConns(1)
	writer.SetMaxIdleConns(1)
	if err := migrate(ctx, writer); err != nil {
		writer.Close()
		return nil, err
	}

	uri.RawQuery += "&mode=ro"
	readers, err := sql.Open("sqlite", uri.String())
	if err != nil {
		writer.Close()
		return nil, err
	}
	readers.SetMaxOpenConns(4)
	readers.SetMaxIdleConns(1)
	store := &Store{
		DB: readers, writer: writer, writes: make(chan writeRequest),
		stop: make(chan struct{}), done: make(chan struct{}), changed: make(chan struct{}),
	}
	go store.writeLoop()
	return store, nil
}

func migrate(ctx context.Context, writer *sql.DB) error {
	var journalMode string
	if err := writer.QueryRowContext(ctx, "PRAGMA journal_mode=WAL").Scan(&journalMode); err != nil {
		return err
	}
	if journalMode != "wal" {
		return fmt.Errorf("SQLite journal mode: %s", journalMode)
	}

	tx, err := writer.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var version int
	if err := tx.QueryRowContext(ctx, "PRAGMA user_version").Scan(&version); err != nil {
		return err
	}
	if version < 0 || version > 15 {
		return fmt.Errorf("unsupported SQLite schema version %d", version)
	}
	if version == 0 {
		if _, err := tx.ExecContext(ctx, schema); err != nil {
			return err
		}
	}
	if version < 2 {
		if _, err := tx.ExecContext(ctx, settingsSchema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=2"); err != nil {
			return err
		}
	}
	if version < 3 {
		if _, err := tx.ExecContext(ctx, m2Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=3"); err != nil {
			return err
		}
	}
	if version < 4 {
		if _, err := tx.ExecContext(ctx, m3Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=4"); err != nil {
			return err
		}
	}
	if version < 5 {
		if _, err := tx.ExecContext(ctx, m35Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=5"); err != nil {
			return err
		}
	}
	if version < 6 {
		if _, err := tx.ExecContext(ctx, m45Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=6"); err != nil {
			return err
		}
	}
	if version < 7 {
		if _, err := tx.ExecContext(ctx, m46Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=7"); err != nil {
			return err
		}
	}
	if version < 8 {
		if _, err := tx.ExecContext(ctx, m47Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=8"); err != nil {
			return err
		}
	}
	if version < 9 {
		if _, err := tx.ExecContext(ctx, m48Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=9"); err != nil {
			return err
		}
	}
	if version < 10 {
		if _, err := tx.ExecContext(ctx, m49Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=10"); err != nil {
			return err
		}
	}
	if version < 11 {
		if _, err := tx.ExecContext(ctx, m50Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=11"); err != nil {
			return err
		}
	}
	if version < 12 {
		if _, err := tx.ExecContext(ctx, m51Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=12"); err != nil {
			return err
		}
	}
	if version < 13 {
		if _, err := tx.ExecContext(ctx, m52Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=13"); err != nil {
			return err
		}
	}
	if version < 14 {
		if _, err := tx.ExecContext(ctx, m53Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=14"); err != nil {
			return err
		}
	}
	if version < 15 {
		if _, err := tx.ExecContext(ctx, m54Schema); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, "PRAGMA user_version=15"); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) Backup(ctx context.Context, path string) error {
	s.writeGate.RLock()
	defer s.writeGate.RUnlock()
	_, err := s.writer.ExecContext(ctx, "VACUUM INTO ?", path)
	return err
}

func (s *Store) Close() error {
	s.closeOnce.Do(func() {
		// Keep the exclusive gate while the writer loop drains. A Write that
		// already holds RLock can still finish; a new Write blocks until Close
		// completes instead of enqueueing onto a stopped writer.
		s.writeGate.Lock()
		close(s.stop)
		<-s.done
		s.writeGate.Unlock()

		// WAL sidecars hold handles on Windows. Close reader connections first,
		// then checkpoint and switch the file back to the rollback journal while
		// the single writer connection is still open. This lets SQLite remove
		// -wal/-shm deterministically before the writer closes.
		readersErr := s.DB.Close()
		var checkpointErr error
		if _, err := s.writer.ExecContext(context.Background(), "PRAGMA wal_checkpoint(TRUNCATE)"); err != nil {
			checkpointErr = err
		}
		var journalMode string
		if err := s.writer.QueryRowContext(context.Background(), "PRAGMA journal_mode=DELETE").Scan(&journalMode); err != nil {
			checkpointErr = errors.Join(checkpointErr, err)
		}
		writerErr := s.writer.Close()
		s.closeErr = errors.Join(checkpointErr, readersErr, writerErr)
	})
	return s.closeErr
}

// Write serializes SQLite transactions and broadcasts committed changes.
func (s *Store) Write(ctx context.Context, mutate Mutation) error {
	s.writeGate.RLock()
	defer s.writeGate.RUnlock()
	request := writeRequest{ctx: ctx, mutate: mutate, result: make(chan error, 1)}
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-s.stop:
		return sql.ErrConnDone
	case s.writes <- request:
	}
	return <-request.result
}

// Changed closes when a write commits. Call before reading to avoid missing an update.
func (s *Store) Changed() <-chan struct{} {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.changed
}

func (s *Store) Notify() {
	s.mu.Lock()
	defer s.mu.Unlock()
	close(s.changed)
	s.changed = make(chan struct{})
}

func (s *Store) writeLoop() {
	defer close(s.done)
	for {
		select {
		case <-s.stop:
			return
		case request := <-s.writes:
			err := s.apply(request)
			if err == nil {
				s.Notify()
			}
			request.result <- err
		}
	}
}

func (s *Store) apply(request writeRequest) error {
	tx, err := s.writer.BeginTx(request.ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := request.mutate(tx); err != nil {
		return err
	}
	return tx.Commit()
}

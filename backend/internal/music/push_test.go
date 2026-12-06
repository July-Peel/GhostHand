package music

import (
	"database/sql"
	"encoding/json"
	"testing"

	"ghosthand/backend/internal/db"
	"ghosthand/proto"
)

func TestDeviceMusicRemoval(t *testing.T) {
	ctx := t.Context()
	store, err := db.Open(ctx, t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer store.Close()
	write := func(change func(*sql.Tx) error) {
		t.Helper()
		if err := store.Write(ctx, change); err != nil {
			t.Fatal(err)
		}
	}
	write(func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `INSERT INTO users(id,username,password_hash,created_at) VALUES (1,'admin','hash',1)`); err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO devices
			(id,name,platform,arch,os_version,group_name,conn_state,helper_state,desktop_state,last_seen_at) VALUES
			('win','Windows','windows','amd64','Windows','', 'online','ready','unlocked',1),
			('android','Android','android','arm64','Android','', 'offline','ready','unlocked',1)`); err != nil {
			return err
		}
		_, err := tx.ExecContext(ctx, `INSERT INTO music_sources
			(id,name,script_content,script_sha256,script_size,verify_status,created_by,created_at,updated_at) VALUES
			('a','A','script a',?,8,'verified',1,1,1),('b','B','script b',?,8,'verified',1,1,1)`,
			proto.SHA256([]byte("script a")), proto.SHA256([]byte("script b")))
		return err
	})
	service := New(ctx, store)
	online := func(id string) bool { return id == "win" }
	if _, err := service.Push(ctx, 1, PushInput{All: true, Sources: []string{"a", "b"}}, online); err != nil {
		t.Fatal(err)
	}
	initial, err := deviceState(ctx, store, "win")
	if err != nil {
		t.Fatal(err)
	}
	apply := func(d Device, hash, status string, loaded ...proto.LoadedMusicSourceStatus) {
		t.Helper()
		if loaded == nil {
			loaded = []proto.LoadedMusicSourceStatus{}
		}
		write(func(tx *sql.Tx) error {
			return ApplyMusicResult(ctx, tx, d.ID, proto.MusicSourceSyncResultPayload{
				OperationID: d.Operation, AppliedBundleHash: hash, State: status, LoadedSources: loaded,
			})
		})
	}
	loadedA := proto.LoadedMusicSourceStatus{ID: "a", Name: "A", State: "loaded"}
	loadedB := proto.LoadedMusicSourceStatus{ID: "b", Name: "B", State: "loaded"}
	apply(initial, initial.DesiredHash, "synced", loadedA, loadedB)

	removed, wake, err := service.RemoveDeviceSource(ctx, "win", "a", true)
	wantHash := proto.MusicBundleHash([]proto.MusicSourceItem{{ID: "b", SHA256: proto.SHA256([]byte("script b")), Priority: 100}})
	if err != nil || !wake || removed.State != "pushing" || removed.Operation == initial.Operation || removed.DesiredHash != wantHash ||
		len(removed.Desired) != 1 || removed.Desired[0].ID != "b" {
		t.Fatalf("remove a: %+v, wake=%t, err=%v", removed, wake, err)
	}
	source, err := service.Get(ctx, "a")
	if err != nil || source.Bound != 1 {
		t.Fatalf("central source after node removal: %+v, err=%v", source, err)
	}
	android, err := deviceState(ctx, store, "android")
	if err != nil || len(android.Desired) != 2 || android.DesiredHash != initial.DesiredHash {
		t.Fatalf("other node changed: %+v, err=%v", android, err)
	}
	duplicate, wake, err := service.RemoveDeviceSource(ctx, "win", "a", true)
	if err != nil || !wake || duplicate.Operation != removed.Operation {
		t.Fatalf("duplicate removal: %+v, wake=%t, err=%v", duplicate, wake, err)
	}
	apply(removed, initial.DesiredHash, "failed")
	retry, wake, err := service.RemoveDeviceSource(ctx, "win", "a", true)
	if err != nil || !wake || retry.State != "pushing" || retry.Operation == removed.Operation {
		t.Fatalf("retry removal: %+v, wake=%t, err=%v", retry, wake, err)
	}
	apply(retry, retry.DesiredHash, "synced", loadedB)

	last, wake, err := service.RemoveDeviceSource(ctx, "win", "b", false)
	if err != nil || wake || last.State != "pending_offline" || last.DesiredHash != "" {
		t.Fatalf("offline removal: %+v, wake=%t, err=%v", last, wake, err)
	}
	var desiredJSON string
	if err := store.QueryRowContext(ctx, `SELECT desired_sources_json FROM device_music_sync_state WHERE device_id='win'`).Scan(&desiredJSON); err != nil || desiredJSON != "[]" {
		t.Fatalf("empty desired snapshot: %q, err=%v", desiredJSON, err)
	}
	devices, err := Devices(ctx, store, "windows")
	if err != nil || len(devices) != 1 || len(devices[0].Desired) != 0 {
		t.Fatalf("offline device list: %+v, err=%v", devices, err)
	}
	var loaded []proto.LoadedMusicSourceStatus
	if err := json.Unmarshal(devices[0].Loaded, &loaded); err != nil || len(loaded) != 1 || loaded[0].ID != "b" {
		t.Fatalf("offline loaded snapshot: %+v, err=%v", loaded, err)
	}
	apply(last, "", "synced")
	empty, err := deviceState(ctx, store, "win")
	if err != nil || empty.State != "synced" || empty.AppliedHash != "" || string(empty.Loaded) != "[]" {
		t.Fatalf("empty applied snapshot: %+v, err=%v", empty, err)
	}

	if _, err := service.Delete(ctx, "a", false); err != nil {
		t.Fatal(err)
	}
	orphan, wake, err := service.RemoveDeviceSource(ctx, "android", "a", false)
	if err != nil || wake || orphan.State != "pending_offline" || len(orphan.Desired) != 1 || orphan.Desired[0].ID != "b" {
		t.Fatalf("remove orphan: %+v, wake=%t, err=%v", orphan, wake, err)
	}
	write(func(tx *sql.Tx) error {
		_, err := tx.ExecContext(ctx, `UPDATE music_sources SET enabled=0, verify_status='failed' WHERE id='b'`)
		return err
	})
	batch, err := service.Push(ctx, 1, PushInput{All: true, Mode: "remove", Sources: []string{"a", "b"}}, online)
	if err != nil || len(batch) != 1 || batch[0].ID != "android" || batch[0].State != "pending_offline" || len(batch[0].Desired) != 0 {
		t.Fatalf("batch remove disabled source: %+v, err=%v", batch, err)
	}
}

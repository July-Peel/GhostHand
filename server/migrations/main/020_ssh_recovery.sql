-- User intent survives a transport outage. Only previously pinned, active relays
-- are eligible when upgrading. Direct sessions are never started by recovery.
ALTER TABLE device_ssh_credentials ADD COLUMN keep_connected INTEGER NOT NULL DEFAULT 0 CHECK(keep_connected IN (0,1));
ALTER TABLE device_ssh_credentials ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE device_ssh_credentials ADD COLUMN retry_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE device_ssh_credentials ADD COLUMN sftp_available INTEGER;
UPDATE device_ssh_credentials SET keep_connected=1
 WHERE enabled=1 AND host_agent_id IS NOT NULL AND host_key_fp<>'';
CREATE INDEX idx_ssh_recovery ON device_ssh_credentials(retry_at)
 WHERE keep_connected=1 AND enabled=0 AND host_agent_id IS NOT NULL;
PRAGMA user_version = 20;

//! Unified probe authorization and device eligibility check (`ProbeAccess`, Stage 3 D06.1).
//!
//! Strict enforcement:
//! - Device must exist with an active (non-revoked) `device_credentials` row.
//! - Explicitly excludes `__chat__`, `is_demo = 1`, and ANY row present in `device_ssh_credentials`
//!   (regardless of `device_ssh_credentials.enabled`).

use gh_probe::{evaluate_probe_eligibility, DeviceProbeSubject, ProbeEligibility};
use rusqlite::{params, OptionalExtension};
use thiserror::Error;

use crate::db::{DbError, SqliteStore};

#[derive(Debug, Error)]
pub enum ProbeAccessError {
    #[error("设备不存在。")]
    NotFound,
    #[error("SSH 接入不支持探针。")]
    SshUnsupported,
    #[error("该设备已吊销、为模拟设备或虚拟会话，不支持探针。")]
    Ineligible(&'static str),
    #[error("设备尚未上报探针能力，请升级 Core 后重试。")]
    UnsupportedCapability,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone)]
pub struct AuthorizedProbeDevice {
    pub device_id: String,
    pub conn_gen: u64,
    pub protocol_version: u32,
    pub fields: Vec<String>,
    pub host_supported: bool,
    pub enabled: bool,
    pub host_enabled: bool,
    pub period_ms: u32,
    pub revision: u64,
    pub applied_revision: Option<u64>,
}

/// Evaluate probe access for a device ID using the exact Stage 3 D06.1 SQL invariant.
pub async fn check_probe_access(
    main: &SqliteStore,
    device_id: &str,
    require_capability: bool,
) -> Result<AuthorizedProbeDevice, ProbeAccessError> {
    let id = device_id.to_owned();
    let row = main
        .read(move |conn| {
            // Check raw device existence & SSH/demo/revoked flags cleanly.
            let dev: Option<(i64, i64, bool, bool)> = conn
                .query_row(
                    "SELECT d.conn_gen, d.is_demo,
                            EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id = d.id AND c.revoked_at IS NULL) AS active_cred,
                            EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id = d.id) AS is_ssh
                     FROM devices d
                     WHERE d.id = ?1",
                    params![id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)? != 0,
                            r.get::<_, i64>(3)? != 0,
                        ))
                    },
                )
                .optional()?;

            let Some((conn_gen, is_demo, active_cred, is_ssh)) = dev else {
                return Ok(None);
            };

            let cfg: Option<(i64, i64, i64, i64, Option<i64>, i64, String)> = conn
                .query_row(
                    "SELECT enabled, host_enabled, period_ms, revision, applied_revision, protocol_version, fields_json
                     FROM device_probe_config
                     WHERE device_id = ?1",
                    params![id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .optional()?;

            Ok(Some((conn_gen, is_demo, active_cred, is_ssh, cfg)))
        })
        .await?;

    let Some((conn_gen, is_demo, active_cred, is_ssh, cfg)) = row else {
        return Err(ProbeAccessError::NotFound);
    };

    if is_ssh {
        return Err(ProbeAccessError::SshUnsupported);
    }

    let (enabled, host_enabled, period_ms, revision, applied_revision, protocol_version, fields) =
        match cfg {
            Some((en, hen, pms, rev, arev, pver, fjson)) => {
                let fields: Vec<String> = serde_json::from_str(&fjson).unwrap_or_default();
                (
                    en != 0,
                    hen != 0,
                    pms.clamp(1000, 3_600_000) as u32,
                    rev.max(0) as u64,
                    arev.map(|v| v.max(0) as u64),
                    pver.max(0) as u32,
                    fields,
                )
            }
            None => (false, false, 15_000, 0, None, 0, Vec::new()),
        };

    let subject = DeviceProbeSubject {
        device_id: device_id.to_owned(),
        revoked: !active_cred,
        is_demo: is_demo != 0,
        has_ssh_credentials: is_ssh,
        probe_protocol_version: protocol_version,
        probe_fields: fields.clone(),
    };

    let host_supported = match evaluate_probe_eligibility(&subject) {
        ProbeEligibility::Eligible { host_supported } => host_supported,
        ProbeEligibility::Denied(gh_probe::EligibilityDeniedReason::SshManaged) => {
            return Err(ProbeAccessError::SshUnsupported);
        }
        ProbeEligibility::Denied(gh_probe::EligibilityDeniedReason::Revoked) => {
            return Err(ProbeAccessError::Ineligible("revoked"));
        }
        ProbeEligibility::Denied(gh_probe::EligibilityDeniedReason::DemoDevice) => {
            return Err(ProbeAccessError::Ineligible("demo_device"));
        }
        ProbeEligibility::Denied(gh_probe::EligibilityDeniedReason::VirtualSession) => {
            return Err(ProbeAccessError::Ineligible("virtual_session"));
        }
        ProbeEligibility::Denied(
            gh_probe::EligibilityDeniedReason::CapabilityUnknown
            | gh_probe::EligibilityDeniedReason::LegacyAgent,
        ) => {
            if require_capability {
                return Err(ProbeAccessError::UnsupportedCapability);
            }
            false
        }
    };

    Ok(AuthorizedProbeDevice {
        device_id: device_id.to_owned(),
        conn_gen: conn_gen.max(0) as u64,
        protocol_version,
        fields,
        host_supported,
        enabled,
        host_enabled,
        period_ms,
        revision,
        applied_revision,
    })
}

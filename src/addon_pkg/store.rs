//! Installed v2 packages on disk.
//!
//! Layout under the store root (kept apart from the v1 add-on directory so v1
//! listing, rollback and cleanup are untouched):
//!
//! ```text
//! <root>/.trust-state.json                revocation serial, per-add-on version floors, seed ledger
//! <root>/<id>/state.json                  current version, history (max 2), enabled flag, per-version records
//! <root>/<id>/versions/<version>/...      immutable verified package contents
//! ```
//!
//! Every state-changing operation returns the [`AuditEvent`]s it produced so the
//! caller (server API, seeding, CLI) can persist them; failures are audited too.

use super::container::{collect_directory, Limits, RawPackage};
use super::manifest::{self, PackageManifest, MANIFEST_FILE, SIGNATURE_FILE};
use super::semver::Version;
use super::trust::{verify_package, Tier, TrustStore, Verified, VerifyContext};
use super::{io_err, AuditEvent, PkgError, PkgResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Versions kept per add-on: the current one plus one last-known-good.
pub const RETAINED_VERSIONS: usize = 2;
const STATE_FILE: &str = "state.json";
const TRUST_STATE_FILE: &str = ".trust-state.json";
const MAX_STATE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// `seed`, `admin` or `auto_update`
    pub source: String,
    pub package_sha256: String,
    pub capabilities: Vec<String>,
    pub granted_by: String,
    pub granted_at: String,
    /// Extra explicit administrator approvals on top of the capability grant (Phase 2b/2c): `providers`
    /// (run this package's WASM providers) and `services` (run its service components).  Off by default,
    /// bound to this grant (an update gets a fresh grant, so approvals never carry over to new code).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<String>,
}

/// The approvals an administrator can give or take back.
pub const APPROVAL_PROVIDERS: &str = "providers";
pub const APPROVAL_SERVICES: &str = "services";
pub const APPROVALS: &[&str] = &[APPROVAL_PROVIDERS, APPROVAL_SERVICES];

impl Grant {
    pub fn has_approval(&self, kind: &str) -> bool {
        self.approvals.iter().any(|a| a == kind)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VersionRecord {
    pub version: String,
    pub package_sha256: String,
    pub manifest_sha256: String,
    pub key_id: String,
    pub tier: Tier,
    pub installed_at: String,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub grant: Option<Grant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AddonState {
    pub id: String,
    pub current: String,
    /// Newest first, includes `current`, at most [`RETAINED_VERSIONS`] entries.
    pub history: Vec<String>,
    pub enabled: bool,
    pub installed_at: String,
    pub versions: BTreeMap<String, VersionRecord>,
}

impl AddonState {
    pub fn current_record(&self) -> Option<&VersionRecord> {
        self.versions.get(&self.current)
    }

    /// Enabled, not revoked and holding a grant: the only state in which a
    /// future runtime may activate the add-on.
    pub fn is_active(&self) -> bool {
        self.enabled
            && self.current_record().is_some_and(|r| !r.revoked && r.grant.is_some())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustState {
    #[serde(default)]
    pub revocation_serial: u64,
    /// Highest version ever installed per add-on (anti-rollback high-water mark).
    #[serde(default)]
    pub floors: BTreeMap<String, String>,
    /// Add-ons (and versions) installed by offline seeding.
    #[serde(default)]
    pub seeded: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Install,
    Update,
    Downgrade,
    Unchanged,
    /// Seeding only: intentionally not installed.
    Skipped,
}

pub struct InstallOptions<'a> {
    pub server_version: &'a str,
    pub now: DateTime<Utc>,
    pub allowed_tiers: &'a [Tier],
    pub allow_downgrade: bool,
    /// `upload`, `seed`, ... recorded in the audit detail.
    pub source: &'a str,
    /// Offline seeding: pre-approved grant, enabled on first install, ledgered.
    pub seed: bool,
}

#[derive(Debug)]
pub struct InstallOutcome {
    pub kind: InstallKind,
    pub state: Option<AddonState>,
    pub events: Vec<AuditEvent>,
    pub skip_reason: Option<String>,
}

#[derive(Debug)]
pub struct InstallFailure {
    pub error: PkgError,
    pub events: Vec<AuditEvent>,
}

pub struct PackageStore {
    root: PathBuf,
}

fn short(hex: &str) -> &str {
    &hex[..hex.len().min(12)]
}

fn write_private_file(path: &Path, bytes: &[u8]) -> PkgResult<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| io_err("write file", e))?;
    file.write_all(bytes).map_err(|e| io_err("write file", e))
}

fn create_private_dir(path: &Path) -> PkgResult<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|e| io_err("create directory", e))
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> PkgResult<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| PkgError::new("io", "cannot encode state"))?;
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    write_private_file(&tmp, &bytes)?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        io_err("replace state file", e)
    })
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> PkgResult<Option<T>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("inspect state file", e)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_STATE_BYTES {
        return Err(PkgError::new("corrupt_state", "state file is not a regular file of acceptable size"));
    }
    let bytes = fs::read(path).map_err(|e| io_err("read state file", e))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| PkgError::new("corrupt_state", "state file is malformed"))
}

fn peek_id(raw: &RawPackage) -> String {
    serde_json::from_slice::<serde_json::Value>(&raw.manifest_bytes)
        .ok()
        .and_then(|v| v.get("id").and_then(|i| i.as_str().map(str::to_string)))
        .filter(|id| manifest::validate_id(id).is_ok())
        .unwrap_or_else(|| "unknown".to_string())
}

impl PackageStore {
    pub fn new(root: PathBuf) -> PackageStore {
        PackageStore { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn addon_dir(&self, id: &str) -> PkgResult<PathBuf> {
        manifest::validate_id(id)?;
        Ok(self.root.join(id))
    }

    pub fn version_dir(&self, id: &str, version: &str) -> PkgResult<PathBuf> {
        Version::parse(version)?;
        Ok(self.addon_dir(id)?.join("versions").join(version))
    }

    pub fn trust_state(&self) -> PkgResult<TrustState> {
        Ok(read_json(&self.root.join(TRUST_STATE_FILE))?.unwrap_or_default())
    }

    fn save_trust_state(&self, state: &TrustState) -> PkgResult<()> {
        create_private_dir(&self.root)?;
        atomic_write_json(&self.root.join(TRUST_STATE_FILE), state)
    }

    pub fn state(&self, id: &str) -> PkgResult<Option<AddonState>> {
        read_json(&self.addon_dir(id)?.join(STATE_FILE))
    }

    fn save_state(&self, state: &AddonState) -> PkgResult<()> {
        let dir = self.addon_dir(&state.id)?;
        create_private_dir(&dir)?;
        atomic_write_json(&dir.join(STATE_FILE), state)
    }

    pub fn list(&self) -> PkgResult<Vec<AddonState>> {
        let mut out = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(io_err("list add-ons", e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| io_err("list add-ons", e))?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
            if name.starts_with('.') || manifest::validate_id(&name).is_err() {
                continue;
            }
            if let Some(state) = self.state(&name)? {
                out.push(state);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// Reject a revocation list older than one already accepted on this node, and
    /// remember the newest serial.
    pub fn accept_revocations(&self, trust: &TrustStore) -> PkgResult<()> {
        let mut state = self.trust_state()?;
        if trust.revocations.serial < state.revocation_serial {
            return Err(PkgError::new(
                "revocation_rollback",
                "revocation list is older than one already accepted on this server",
            ));
        }
        if trust.revocations.serial > state.revocation_serial {
            state.revocation_serial = trust.revocations.serial;
            self.save_trust_state(&state)?;
        }
        Ok(())
    }

    fn reject(&self, raw: &RawPackage, error: PkgError, source: &str) -> InstallFailure {
        let id = peek_id(raw);
        let detail = format!("source={source} code={} sha256={}", error.code, short(&raw.package_sha256));
        InstallFailure { events: vec![AuditEvent::failure("addon.install.rejected", &id, detail)], error }
    }

    pub fn install(
        &self,
        raw: &RawPackage,
        trust: &TrustStore,
        opts: &InstallOptions,
    ) -> Result<InstallOutcome, InstallFailure> {
        self.accept_revocations(trust).map_err(|e| self.reject(raw, e, opts.source))?;
        let mut trust_state = self.trust_state().map_err(|e| self.reject(raw, e, opts.source))?;
        let hint = peek_id(raw);
        let floor = trust_state.floors.get(&hint).cloned();
        let ctx = VerifyContext {
            server_version: opts.server_version,
            now: opts.now,
            allowed_tiers: opts.allowed_tiers,
            version_floor: floor.as_deref(),
            allow_downgrade: opts.allow_downgrade,
            recheck_installed: false,
        };
        let verified = match verify_package(raw, trust, &ctx) {
            Ok(v) => v,
            // Seeding is idempotent: an older bundled package is not an error.
            Err(e) if opts.seed && e.code == "downgrade" => {
                return Ok(InstallOutcome {
                    kind: InstallKind::Skipped,
                    state: None,
                    events: Vec::new(),
                    skip_reason: Some("bundled version is older than the installed high-water mark".into()),
                })
            }
            Err(e) => return Err(self.reject(raw, e, opts.source)),
        };
        self.commit(raw, verified, &mut trust_state, opts)
            .map_err(|e| self.reject(raw, e, opts.source))
    }

    fn commit(
        &self,
        raw: &RawPackage,
        verified: Verified,
        trust_state: &mut TrustState,
        opts: &InstallOptions,
    ) -> PkgResult<InstallOutcome> {
        let id = verified.manifest.id.clone();
        let version = verified.manifest.version.clone();
        let new_version = Version::parse(&version)?;
        let existing = self.state(&id)?;

        if opts.seed {
            let reason = match &existing {
                Some(state) if Version::parse(&state.current)? >= new_version => {
                    Some("already installed at the same or a newer version")
                }
                None if trust_state.seeded.contains_key(&id) => {
                    Some("previously seeded and then removed by an administrator")
                }
                _ => None,
            };
            if let Some(reason) = reason {
                return Ok(InstallOutcome {
                    kind: InstallKind::Skipped,
                    state: existing,
                    events: Vec::new(),
                    skip_reason: Some(reason.to_string()),
                });
            }
        }
        if let Some(state) = &existing {
            if let Some(record) = state.versions.get(&version) {
                if record.package_sha256 == verified.package_sha256 {
                    if state.current == version {
                        return Ok(InstallOutcome {
                            kind: InstallKind::Unchanged,
                            state: existing,
                            events: Vec::new(),
                            skip_reason: None,
                        });
                    }
                } else if opts.seed && record.manifest_sha256 == verified.manifest_sha256 {
                    // 0.1.12-rc.2: a re-signed copy of the same bundled package (identical signed manifest, so
                    // identical per-file digests; only the signature envelope differs) is not a conflict.
                    return Ok(InstallOutcome {
                        kind: InstallKind::Skipped,
                        state: existing,
                        events: Vec::new(),
                        skip_reason: Some("bundled package is a re-signed copy of the installed version".into()),
                    });
                } else {
                    return Err(PkgError::new(
                        "version_conflict",
                        "this version is already installed with different contents",
                    ));
                }
            }
        }

        let version_dir = self.version_dir(&id, &version)?;
        let reuse_dir = existing.as_ref().is_some_and(|s| s.versions.contains_key(&version)) && version_dir.is_dir();
        if !reuse_dir {
            self.write_version_dir(&id, &version_dir, raw)?;
        }

        let kind = match &existing {
            None => InstallKind::Install,
            Some(state) if new_version > Version::parse(&state.current)? => InstallKind::Update,
            Some(_) => InstallKind::Downgrade,
        };
        let now = opts.now.to_rfc3339();
        let capabilities = verified.manifest.capability_kinds();
        let previous_record = existing.as_ref().and_then(|s| s.current_record().cloned());
        let own_old_grant = existing
            .as_ref()
            .and_then(|s| s.versions.get(&version))
            .and_then(|r| r.grant.clone());
        // Phase 3: a seeded (bundled, first-party only) package's WASM providers are pre-approved -- the
        // release ships them as part of the core -- but the approval is still recorded and audited below.
        // Service components are never pre-approved.
        let seed_approvals: Vec<String> = if opts.seed && verified.manifest.components.iter().any(|c| c.kind == "provider") {
            vec![APPROVAL_PROVIDERS.to_string()]
        } else {
            Vec::new()
        };
        let grant = if opts.seed {
            Some(Grant {
                source: "seed".into(),
                package_sha256: verified.package_sha256.clone(),
                capabilities: capabilities.clone(),
                granted_by: "seed".into(),
                granted_at: now.clone(),
                approvals: seed_approvals.clone(),
            })
        } else if let Some(old) = own_old_grant {
            Some(old)
        } else if let (Some(prev), InstallKind::Update) = (&previous_record, kind) {
            // Auto-grant only for first-party updates by the same key that request
            // nothing the administrator has not already approved.
            let prior = prev.grant.as_ref();
            let covered = prior.is_some_and(|g| capabilities.iter().all(|c| g.capabilities.contains(c)));
            if verified.tier == Tier::FirstParty && prev.key_id == verified.key_id && covered {
                Some(Grant {
                    source: "auto_update".into(),
                    package_sha256: verified.package_sha256.clone(),
                    capabilities: capabilities.clone(),
                    granted_by: "auto_update".into(),
                    granted_at: now.clone(),
                    approvals: Vec::new(), // approvals never carry over to new code
                })
            } else {
                None
            }
        } else {
            None
        };
        let record = VersionRecord {
            version: version.clone(),
            package_sha256: verified.package_sha256.clone(),
            manifest_sha256: verified.manifest_sha256.clone(),
            key_id: verified.key_id.clone(),
            tier: verified.tier,
            installed_at: now.clone(),
            revoked: false,
            grant,
        };
        let from_version = existing.as_ref().map(|s| s.current.clone());
        let mut state = match existing {
            Some(state) => state,
            None => AddonState {
                id: id.clone(),
                current: version.clone(),
                history: Vec::new(),
                enabled: opts.seed,
                installed_at: now.clone(),
                versions: BTreeMap::new(),
            },
        };
        state.versions.insert(version.clone(), record);
        state.current = version.clone();
        state.history.retain(|v| v != &version);
        state.history.insert(0, version.clone());
        let dropped: Vec<String> = state.history.split_off(RETAINED_VERSIONS.min(state.history.len()));
        for old in &dropped {
            state.versions.remove(old);
        }

        if kind != InstallKind::Downgrade {
            let raise = trust_state
                .floors
                .get(&id)
                .map(|f| Version::parse(f).map(|f| new_version > f).unwrap_or(true))
                .unwrap_or(true);
            if raise {
                trust_state.floors.insert(id.clone(), version.clone());
            }
        }
        if opts.seed {
            trust_state.seeded.insert(id.clone(), version.clone());
        }
        self.save_state(&state)?;
        self.save_trust_state(trust_state)?;
        for old in dropped {
            if let Ok(dir) = self.version_dir(&id, &old) {
                let _ = fs::remove_dir_all(dir);
            }
        }

        let event_type = match kind {
            InstallKind::Install => "addon.install",
            InstallKind::Update => "addon.update",
            _ => "addon.downgrade",
        };
        let mut detail = format!(
            "source={} version={} key={} tier={} sha256={}",
            opts.source,
            version,
            verified.key_id,
            verified.tier.as_str(),
            short(&verified.package_sha256)
        );
        if let Some(from) = from_version {
            detail.push_str(&format!(" from={from}"));
        }
        let mut events = vec![AuditEvent::success(event_type, &id, detail)];
        for approval in &seed_approvals {
            events.push(AuditEvent::success(
                "addon.approval.grant",
                &id,
                format!("approval={approval} actor=seed version={version} tier={}", verified.tier.as_str()),
            ));
        }
        Ok(InstallOutcome { kind, state: Some(state), events, skip_reason: None })
    }

    fn write_version_dir(&self, id: &str, final_dir: &Path, raw: &RawPackage) -> PkgResult<()> {
        let addon_dir = self.addon_dir(id)?;
        create_private_dir(&addon_dir.join("versions"))?;
        let stage = self.root.join(format!(".stage-{}", uuid::Uuid::new_v4().simple()));
        let result = (|| {
            create_private_dir(&stage)?;
            write_private_file(&stage.join(MANIFEST_FILE), &raw.manifest_bytes)?;
            if let Some(sig) = &raw.signature_bytes {
                write_private_file(&stage.join(SIGNATURE_FILE), sig)?;
            }
            for (path, data) in &raw.files {
                manifest::validate_relative_path(path)?;
                let target = stage.join(path);
                if let Some(parent) = target.parent() {
                    create_private_dir(parent)?;
                }
                write_private_file(&target, data)?;
            }
            if final_dir.exists() {
                fs::remove_dir_all(final_dir).map_err(|e| io_err("replace version directory", e))?;
            }
            fs::rename(&stage, final_dir).map_err(|e| io_err("publish version directory", e))
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&stage);
        }
        result
    }

    fn require_state(&self, id: &str) -> PkgResult<AddonState> {
        self.state(id)?.ok_or_else(|| PkgError::new("not_found", "add-on is not installed"))
    }

    fn stored_manifest(&self, id: &str, version: &str) -> PkgResult<PackageManifest> {
        let path = self.version_dir(id, version)?.join(MANIFEST_FILE);
        let bytes = fs::read(path).map_err(|e| io_err("read stored manifest", e))?;
        PackageManifest::parse(&bytes)
    }

    /// Enable (or disable) an add-on.  Enabling needs a grant; an administrator's
    /// click grants the manifest's capabilities only when none of them is high risk.
    pub fn set_enabled(&self, id: &str, enable: bool, now: DateTime<Utc>) -> Result<(AddonState, Vec<AuditEvent>), InstallFailure> {
        let fail = |error: PkgError, kind: &'static str| {
            let detail = format!("code={}", error.code);
            InstallFailure { events: vec![AuditEvent::failure(kind, id, detail)], error }
        };
        let kind = if enable { "addon.enable" } else { "addon.disable" };
        let mut state = self.require_state(id).map_err(|e| fail(e, kind))?;
        if enable {
            let record = state
                .current_record()
                .cloned()
                .ok_or_else(|| fail(PkgError::new("corrupt_state", "current version record is missing"), kind))?;
            if record.revoked {
                return Err(fail(PkgError::new("revoked", "this version has been revoked"), kind));
            }
            if record.grant.is_none() {
                let manifest = self.stored_manifest(id, &state.current).map_err(|e| fail(e, kind))?;
                if manifest.is_high_risk() {
                    return Err(fail(
                        PkgError::new(
                            "approval_required",
                            "this add-on requests hardware, model or service access and needs an execution approval",
                        ),
                        kind,
                    ));
                }
                let grant = Grant {
                    source: "admin".into(),
                    package_sha256: record.package_sha256.clone(),
                    capabilities: manifest.capability_kinds(),
                    granted_by: "administrator".into(),
                    granted_at: now.to_rfc3339(),
                    approvals: Vec::new(),
                };
                if let Some(r) = state.versions.get_mut(&state.current.clone()) {
                    r.grant = Some(grant);
                }
            }
        }
        state.enabled = enable;
        self.save_state(&state).map_err(|e| fail(e, kind))?;
        let detail = format!("version={}", state.current);
        Ok((state.clone(), vec![AuditEvent::success(kind, id, detail)]))
    }

    /// Give (`grant = true`) or take back one explicit approval (`providers` / `services`) for the *current*
    /// version.  Approving requires that the package really ships such a component, never works on a revoked
    /// version, and creates the capability grant if the administrator has not enabled the add-on yet (this is
    /// the "execution approval" high-risk packages need).  Every call is audited, successes and refusals.
    pub fn set_approval(
        &self,
        id: &str,
        kind: &str,
        grant: bool,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<(AddonState, Vec<AuditEvent>), InstallFailure> {
        let event = if grant { "addon.approval.grant" } else { "addon.approval.revoke" };
        let fail = |error: PkgError| {
            let detail = format!("approval={kind} code={}", error.code);
            InstallFailure { events: vec![AuditEvent::failure(event, id, detail)], error }
        };
        if !APPROVALS.contains(&kind) {
            return Err(fail(PkgError::new("bad_request", "unknown approval")));
        }
        let mut state = self.require_state(id).map_err(fail)?;
        let current = state.current.clone();
        let record = state
            .current_record()
            .cloned()
            .ok_or_else(|| fail(PkgError::new("corrupt_state", "current version record is missing")))?;
        if grant {
            if record.revoked {
                return Err(fail(PkgError::new("revoked", "this version has been revoked")));
            }
            let manifest = self.stored_manifest(id, &current).map_err(fail)?;
            let component = if kind == APPROVAL_PROVIDERS { "provider" } else { "service" };
            if !manifest.components.iter().any(|c| c.kind == component) {
                return Err(fail(PkgError::new("not_applicable", format!("this package has no {component} component"))));
            }
            if record.grant.is_none() {
                let new_grant = Grant {
                    source: "admin".into(),
                    package_sha256: record.package_sha256.clone(),
                    capabilities: manifest.capability_kinds(),
                    granted_by: actor.to_string(),
                    granted_at: now.to_rfc3339(),
                    approvals: Vec::new(),
                };
                if let Some(r) = state.versions.get_mut(&current) {
                    r.grant = Some(new_grant);
                }
            }
        }
        let Some(g) = state.versions.get_mut(&current).and_then(|r| r.grant.as_mut()) else {
            // Revoking an approval nobody gave is not an error, but there is nothing to change.
            return Ok((state.clone(), vec![AuditEvent::success(event, id, format!("approval={kind} version={current} changed=false"))]));
        };
        let had = g.has_approval(kind);
        if grant && !had {
            g.approvals.push(kind.to_string());
            g.approvals.sort();
        } else if !grant {
            g.approvals.retain(|a| a != kind);
        }
        let changed = had != grant;
        self.save_state(&state).map_err(fail)?;
        let detail = format!("approval={kind} version={current} by={actor} changed={changed}");
        Ok((state.clone(), vec![AuditEvent::success(event, id, detail)]))
    }

    /// Remove an add-on and its retained versions.  The version floor and seed
    /// ledger stay, so a removed add-on cannot be silently re-seeded or rolled back.
    pub fn remove(&self, id: &str) -> Result<Vec<AuditEvent>, InstallFailure> {
        let fail = |error: PkgError| {
            let detail = format!("code={}", error.code);
            InstallFailure { events: vec![AuditEvent::failure("addon.remove", id, detail)], error }
        };
        let state = self.require_state(id).map_err(fail)?;
        let dir = self.addon_dir(id).map_err(fail)?;
        fs::remove_dir_all(&dir).map_err(|e| fail(io_err("remove add-on", e)))?;
        Ok(vec![AuditEvent::success("addon.remove", id, format!("version={}", state.current))])
    }

    fn load_raw(&self, id: &str, record: &VersionRecord) -> PkgResult<RawPackage> {
        let dir = self.version_dir(id, &record.version)?;
        let (manifest_bytes, files) = collect_directory(&dir, &Limits::default())?;
        let signature_bytes = fs::read(dir.join(SIGNATURE_FILE)).map_err(|e| io_err("read stored signature", e))?;
        Ok(RawPackage {
            manifest_bytes,
            signature_bytes: Some(signature_bytes),
            files,
            package_sha256: record.package_sha256.clone(),
        })
    }

    /// Switch to a retained version (default: the previous one), re-verifying the
    /// stored files against the *current* trust store and revocations first.
    pub fn rollback(
        &self,
        id: &str,
        target: Option<&str>,
        trust: &TrustStore,
        server_version: &str,
        now: DateTime<Utc>,
    ) -> Result<(AddonState, Vec<AuditEvent>), InstallFailure> {
        let fail = |error: PkgError| {
            let detail = format!("code={}", error.code);
            InstallFailure { events: vec![AuditEvent::failure("addon.rollback", id, detail)], error }
        };
        self.accept_revocations(trust).map_err(fail)?;
        let mut state = self.require_state(id).map_err(fail)?;
        let target = match target {
            Some(t) => t.to_string(),
            None => state
                .history
                .iter()
                .find(|v| **v != state.current)
                .cloned()
                .ok_or_else(|| fail(PkgError::new("no_rollback", "no retained version to roll back to")))?,
        };
        if target == state.current || !state.history.contains(&target) {
            return Err(fail(PkgError::new("no_rollback", "version is not a retained rollback target")));
        }
        let record = state
            .versions
            .get(&target)
            .cloned()
            .ok_or_else(|| fail(PkgError::new("corrupt_state", "version record is missing")))?;
        let raw = self.load_raw(id, &record).map_err(fail)?;
        let ctx = VerifyContext {
            server_version,
            now,
            allowed_tiers: &Tier::ALL,
            version_floor: None,
            allow_downgrade: true,
            recheck_installed: true,
        };
        verify_package(&raw, trust, &ctx).map_err(fail)?;
        let from = state.current.clone();
        state.current = target.clone();
        state.history.retain(|v| v != &target);
        state.history.insert(0, target.clone());
        self.save_state(&state).map_err(fail)?;
        Ok((
            state.clone(),
            vec![AuditEvent::success("addon.rollback", id, format!("from={from} to={target}"))],
        ))
    }

    /// Mark retained versions that a (new) revocation list now covers and disable
    /// any add-on whose current version is revoked.  Run after loading the trust store.
    pub fn reconcile_revocations(&self, trust: &TrustStore) -> PkgResult<Vec<AuditEvent>> {
        self.accept_revocations(trust)?;
        let mut events = Vec::new();
        for mut state in self.list()? {
            let mut changed = false;
            let hard_floor = trust
                .revocations
                .min_versions
                .get(&state.id)
                .and_then(|v| Version::parse(v).ok());
            for record in state.versions.values_mut() {
                let below = match (&hard_floor, Version::parse(&record.version)) {
                    (Some(floor), Ok(v)) => v < *floor,
                    _ => false,
                };
                let revoked = trust.is_key_revoked(&record.key_id)
                    || trust.revocations.revoked_versions.contains(&(state.id.clone(), record.version.clone()))
                    || trust.revocations.revoked_package_sha256.contains(&record.package_sha256)
                    || below;
                if revoked && !record.revoked {
                    record.revoked = true;
                    changed = true;
                    events.push(AuditEvent::success(
                        "addon.revoked",
                        &state.id,
                        format!("version={} key={}", record.version, record.key_id),
                    ));
                }
            }
            if state.current_record().is_some_and(|r| r.revoked) && state.enabled {
                state.enabled = false;
                changed = true;
                events.push(AuditEvent::success("addon.disable", &state.id, "reason=revoked".to_string()));
            }
            if changed {
                self.save_state(&state)?;
            }
        }
        Ok(events)
    }
}

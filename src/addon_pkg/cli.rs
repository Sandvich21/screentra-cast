//! Implementation of the `screentra-addon` command-line tool.  The binary is a
//! thin wrapper (`src/bin/screentra-addon.rs`) so the commands are unit-tested
//! with the server's own test run.
//!
//! ```text
//! screentra-addon keygen [--out-dir DIR] [--name NAME] [--local] [--prefix P]
//! screentra-addon trust-entry --pub FILE --label L --tier T --prefix P... [--not-after T] [--root] [--max-capability C]...
//! screentra-addon trust-add --trust-file FILE <same options as trust-entry>
//! screentra-addon validate <dir | package.scpkg>
//! screentra-addon pack <src-dir> -o OUT.scpkg [--key KEY] [--signed-at T]
//! screentra-addon sign <package.scpkg> --key KEY [-o OUT] [--signed-at T]
//! screentra-addon verify <package.scpkg> --trust-dir DIR [--legacy-key PUB] [--server-version V]
//!                        [--now T] [--tier T,T] [--floor V] [--allow-downgrade]
//! screentra-addon revoke --key ROOT_KEY -o DIR [--serial N] [--revoke-key ID]... [--revoke-version ID@VER]...
//!                        [--revoke-package SHA256]... [--min-version ID@VER]...
//! ```
//!
//! Dev-only key workflow: `keygen --local` creates a `local`-tier key under
//! `~/.config/screentra-addon/dev` and prints the trust entry; nothing is ever
//! installed into the server's trust store automatically — an administrator
//! copies the entry into `trust.json` (or runs `trust-add`) on purpose.

use super::builder::{finalize_manifest, resign, sign_manifest_bytes};
use super::container::{collect_directory, encode_package, read_package, Limits};
use super::crypto;
use super::manifest::PackageManifest;
use super::trust::{
    sign_revocations, verify_package, RevocationDoc, RevokedVersion, Tier, TrustFile, TrustStore, TrustedKey,
    VerifyContext, REVOCATIONS_FILE, REVOCATIONS_FORMAT, REVOCATIONS_SIG_FILE, TRUST_FORMAT,
};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type CliResult = Result<String, String>;

const SERVER_VERSION_DEFAULT: &str = env!("CARGO_PKG_VERSION");

struct Args {
    positional: Vec<String>,
    options: BTreeMap<String, Vec<String>>,
    flags: Vec<String>,
}

const FLAG_NAMES: &[&str] = &["local", "root", "allow-downgrade"];

fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args { positional: vec![], options: BTreeMap::new(), flags: vec![] };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let name = if arg == "-o" { Some("out") } else { arg.strip_prefix("--") };
        match name {
            Some(name) if FLAG_NAMES.contains(&name) => parsed.flags.push(name.to_string()),
            Some(name) => {
                i += 1;
                let value = args.get(i).ok_or_else(|| format!("--{name} needs a value"))?;
                parsed.options.entry(name.to_string()).or_default().push(value.clone());
            }
            None => parsed.positional.push(arg.clone()),
        }
        i += 1;
    }
    Ok(parsed)
}

impl Args {
    fn one(&self, name: &str) -> Result<Option<&str>, String> {
        match self.options.get(name) {
            None => Ok(None),
            Some(v) if v.len() == 1 => Ok(Some(v[0].as_str())),
            Some(_) => Err(format!("--{name} may be given once")),
        }
    }
    fn require(&self, name: &str) -> Result<&str, String> {
        self.one(name)?.ok_or_else(|| format!("--{name} is required"))
    }
    fn many(&self, name: &str) -> Vec<&str> {
        self.options.get(name).map(|v| v.iter().map(String::as_str).collect()).unwrap_or_default()
    }
    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
    fn target(&self) -> Result<&str, String> {
        match self.positional.as_slice() {
            [one] => Ok(one),
            _ => Err("expected exactly one path argument".to_string()),
        }
    }
}

fn pkg<T>(r: super::PkgResult<T>) -> Result<T, String> {
    r.map_err(|e| e.message)
}

fn now_from(args: &Args) -> Result<DateTime<Utc>, String> {
    match args.one("now")? {
        Some(text) => DateTime::parse_from_rfc3339(text)
            .map(|t| t.with_timezone(&Utc))
            .map_err(|_| "--now must be an RFC 3339 timestamp".to_string()),
        None => Ok(Utc::now()),
    }
}

fn signed_at(args: &Args) -> Result<String, String> {
    Ok(match args.one("signed-at")? {
        Some(text) => {
            DateTime::parse_from_rfc3339(text).map_err(|_| "--signed-at must be an RFC 3339 timestamp".to_string())?;
            text.to_string()
        }
        None => Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
}

fn read_signing_key(path: &str) -> Result<crypto::SigningKey, String> {
    let path = Path::new(path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::symlink_metadata(path).map_err(|e| format!("cannot read key: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("key path is not a regular file".to_string());
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("refusing to use a private key that is readable by group or others (chmod 600)".to_string());
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read key: {e}"))?;
    pkg(crypto::signing_key_from_pem(&text))
}

fn parse_tier(text: &str) -> Result<Tier, String> {
    match text {
        "first_party" | "first-party" => Ok(Tier::FirstParty),
        "local" => Ok(Tier::Local),
        "third_party" | "third-party" => Ok(Tier::ThirdParty),
        _ => Err("tier must be first_party, local or third_party".to_string()),
    }
}

fn default_dev_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".config/screentra-addon/dev"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn cmd_keygen(args: &Args) -> CliResult {
    let local = args.flag("local");
    let dir = match args.one("out-dir")? {
        Some(d) => PathBuf::from(d),
        None if local => default_dev_dir(),
        None => PathBuf::from("."),
    };
    let name = args.one("name")?.unwrap_or(if local { "dev-local" } else { "addon-signing" });
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("--name may only contain letters, digits, '-' and '_'".to_string());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create output directory: {e}"))?;
    #[cfg(unix)]
    if local {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let (key, pkcs8) = pkg(crypto::SigningKey::generate())?;
    let key_path = dir.join(format!("{name}.key"));
    let pub_path = dir.join(format!("{name}.pub"));
    pkg(crypto::write_new_private_file(&key_path, crypto::private_key_to_pem(&pkcs8).as_bytes()))?;
    pkg(crypto::write_new_private_file(&pub_path, crypto::public_key_to_spki_pem(&key.public_key()).as_bytes()))?;
    let mut out = format!(
        "key id:      {}\nprivate key: {} (mode 0600, keep it secret)\npublic key:  {}\n",
        key.key_id(),
        key_path.display(),
        pub_path.display()
    );
    if local {
        let prefix = args.one("prefix")?.unwrap_or("dev");
        let entry = TrustedKey::from_public_key("local development key", Tier::Local, &key.public_key(), &[prefix]);
        out.push_str(&format!(
            "\nDev-only key: tier=local, may only sign ids '{prefix}' and '{prefix}.*'.\nAdd this entry to the server's trust.json on purpose (or run `trust-add`):\n{}\n",
            serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())?
        ));
    }
    Ok(out)
}

fn trust_entry_from(args: &Args) -> Result<TrustedKey, String> {
    let pem = std::fs::read_to_string(args.require("pub")?).map_err(|e| format!("cannot read public key: {e}"))?;
    let public = pkg(crypto::public_key_from_spki_pem(&pem))?;
    let tier = parse_tier(args.require("tier")?)?;
    let prefixes = args.many("prefix");
    if prefixes.is_empty() {
        return Err("at least one --prefix is required (use '*' only for first_party/local keys)".to_string());
    }
    let mut entry = TrustedKey::from_public_key(args.require("label")?, tier, &public, &prefixes);
    entry.not_after = args.one("not-after")?.map(str::to_string);
    entry.not_before = args.one("not-before")?.map(str::to_string);
    entry.can_sign_revocations = args.flag("root");
    let caps = args.many("max-capability");
    if !caps.is_empty() {
        entry.max_capabilities = Some(caps.iter().map(|c| c.to_string()).collect());
    }
    // Reuse the store's validation (ids, prefixes, window, capability names).
    pkg(TrustStore::from_keys(vec![entry.clone()]))?;
    Ok(entry)
}

fn cmd_trust_entry(args: &Args) -> CliResult {
    let entry = trust_entry_from(args)?;
    serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())
}

fn cmd_trust_add(args: &Args) -> CliResult {
    let entry = trust_entry_from(args)?;
    let path = PathBuf::from(args.require("trust-file")?);
    let mut file = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<TrustFile>(&bytes).map_err(|_| "trust file is malformed".to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TrustFile { format: TRUST_FORMAT.into(), keys: vec![] },
        Err(e) => return Err(format!("cannot read trust file: {e}")),
    };
    if file.keys.iter().any(|k| k.id == entry.id) {
        return Err("that key is already in the trust file".to_string());
    }
    let id = entry.id.clone();
    file.keys.push(entry);
    pkg(TrustStore::from_keys(file.keys.clone()))?;
    let bytes = serde_json::to_vec_pretty(&file).map_err(|e| e.to_string())?;
    std::fs::write(&path, bytes).map_err(|e| format!("cannot write trust file: {e}"))?;
    Ok(format!("added {id} to {}", path.display()))
}

fn load_for_validate(target: &str) -> Result<PackageManifest, String> {
    let path = Path::new(target);
    if path.is_dir() {
        let (bytes, files) = pkg(collect_directory(path, &Limits::default()))?;
        let template: PackageManifest =
            serde_json::from_slice(&bytes).map_err(|e| format!("manifest.json is not valid: {e}"))?;
        // Validate exactly what `pack` would produce.
        let finalized = pkg(finalize_manifest(template, &files))?;
        pkg(PackageManifest::parse(&finalized))
    } else {
        let raw = pkg(read_package(path, &Limits::default()))?;
        let manifest = pkg(PackageManifest::parse(&raw.manifest_bytes))?;
        // Structure only: files must match the listed digests.
        for path in raw.files.keys() {
            if !manifest.files.contains_key(path) {
                return Err("package contains a file the manifest does not list".to_string());
            }
        }
        for (path, digest) in &manifest.files {
            let data = raw.files.get(path).ok_or_else(|| format!("missing file {path}"))?;
            let expected = pkg(super::manifest::parse_digest(digest))?;
            if super::sha256_hex(data) != expected {
                return Err(format!("digest mismatch for {path}"));
            }
        }
        Ok(manifest)
    }
}

fn cmd_validate(args: &Args) -> CliResult {
    let manifest = load_for_validate(args.target()?)?;
    Ok(format!(
        "ok: {} {} ({} files, capabilities: {})",
        manifest.id,
        manifest.version,
        manifest.files.len(),
        if manifest.capabilities.is_empty() { "none".to_string() } else { manifest.capability_kinds().join(", ") }
    ))
}

fn cmd_pack(args: &Args) -> CliResult {
    let source = Path::new(args.target()?);
    let out = PathBuf::from(args.require("out")?);
    if out.exists() {
        return Err("output file already exists".to_string());
    }
    let (bytes, files) = pkg(collect_directory(source, &Limits::default()))?;
    let template: PackageManifest = serde_json::from_slice(&bytes).map_err(|e| format!("manifest.json is not valid: {e}"))?;
    let manifest_bytes = pkg(finalize_manifest(template, &files))?;
    let signature = match args.one("key")? {
        Some(path) => {
            let key = read_signing_key(path)?;
            Some(pkg(sign_manifest_bytes(&manifest_bytes, &key, &signed_at(args)?))?)
        }
        None => None,
    };
    let archive = pkg(encode_package(&manifest_bytes, signature.as_deref(), &files))?;
    std::fs::write(&out, &archive).map_err(|e| format!("cannot write package: {e}"))?;
    Ok(format!(
        "wrote {} ({} bytes, sha256 {}){}",
        out.display(),
        archive.len(),
        super::sha256_hex(&archive),
        if signature.is_some() { "" } else { " — UNSIGNED; run `sign`" }
    ))
}

fn cmd_sign(args: &Args) -> CliResult {
    let path = Path::new(args.target()?);
    let raw = pkg(read_package(path, &Limits::default()))?;
    pkg(PackageManifest::parse(&raw.manifest_bytes))?;
    let key = read_signing_key(args.require("key")?)?;
    let archive = pkg(resign(&raw, &key, &signed_at(args)?))?;
    let out = args.one("out")?.map(PathBuf::from).unwrap_or_else(|| path.to_path_buf());
    std::fs::write(&out, &archive).map_err(|e| format!("cannot write package: {e}"))?;
    Ok(format!("signed {} with {} (sha256 {})", out.display(), key.key_id(), super::sha256_hex(&archive)))
}

fn cmd_verify(args: &Args) -> CliResult {
    let raw = pkg(read_package(Path::new(args.target()?), &Limits::default()))?;
    let now = now_from(args)?;
    let legacy = args.one("legacy-key")?.map(PathBuf::from);
    let trust = pkg(TrustStore::load(Path::new(args.require("trust-dir")?), legacy.as_deref(), now))?;
    let tiers: Vec<Tier> = match args.one("tier")? {
        Some(list) => list.split(',').map(|t| parse_tier(t.trim())).collect::<Result<_, _>>()?,
        None => Tier::ALL.to_vec(),
    };
    let ctx = VerifyContext {
        server_version: args.one("server-version")?.unwrap_or(SERVER_VERSION_DEFAULT),
        now,
        allowed_tiers: &tiers,
        version_floor: args.one("floor")?,
        allow_downgrade: args.flag("allow-downgrade"),
        recheck_installed: false,
    };
    let verified = verify_package(&raw, &trust, &ctx).map_err(|e| format!("REJECTED [{}]: {}", e.code, e.message))?;
    Ok(format!(
        "VERIFIED {} {}\n  key:    {} ({})\n  tier:   {}\n  files:  {}\n  sha256: {}",
        verified.manifest.id,
        verified.manifest.version,
        verified.key_id,
        trust.key(&verified.key_id).map(|k| k.label.as_str()).unwrap_or("?"),
        verified.tier.as_str(),
        verified.manifest.files.len(),
        verified.package_sha256
    ))
}

fn split_id_version(item: &str) -> Result<(String, String), String> {
    item.split_once('@')
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .ok_or_else(|| "expected ID@VERSION".to_string())
}

fn cmd_revoke(args: &Args) -> CliResult {
    let key = read_signing_key(args.require("key")?)?;
    let out = PathBuf::from(args.require("out")?);
    let serial = match args.one("serial")? {
        Some(s) => s.parse::<u64>().map_err(|_| "--serial must be a number".to_string())?,
        None => Utc::now().timestamp().max(0) as u64,
    };
    let mut doc = RevocationDoc {
        format: REVOCATIONS_FORMAT.into(),
        serial,
        issued_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        revoked_key_ids: args.many("revoke-key").iter().map(|s| s.to_string()).collect(),
        revoked_versions: vec![],
        revoked_package_sha256: args.many("revoke-package").iter().map(|s| s.to_string()).collect(),
        min_versions: BTreeMap::new(),
    };
    for item in args.many("revoke-version") {
        let (id, version) = split_id_version(item)?;
        doc.revoked_versions.push(RevokedVersion { id, version });
    }
    for item in args.many("min-version") {
        let (id, version) = split_id_version(item)?;
        doc.min_versions.insert(id, version);
    }
    let (doc_bytes, sig_bytes) = pkg(sign_revocations(&doc, &key, &doc.issued_at.clone()))?;
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot create output directory: {e}"))?;
    std::fs::write(out.join(REVOCATIONS_FILE), doc_bytes).map_err(|e| e.to_string())?;
    std::fs::write(out.join(REVOCATIONS_SIG_FILE), sig_bytes).map_err(|e| e.to_string())?;
    Ok(format!(
        "wrote {}/{{{REVOCATIONS_FILE},{REVOCATIONS_SIG_FILE}}} (serial {serial}); the signing key must be a trust entry with can_sign_revocations",
        out.display()
    ))
}

pub const USAGE: &str = "usage: screentra-addon <keygen|trust-entry|trust-add|validate|pack|sign|verify|revoke|help> [options]\nSee the header of src/addon_pkg/cli.rs or docs/ADDON_REVAMP.md.";

pub fn run(argv: &[String]) -> CliResult {
    let Some((command, rest)) = argv.split_first() else {
        return Err(USAGE.to_string());
    };
    let args = parse(rest)?;
    match command.as_str() {
        "keygen" => cmd_keygen(&args),
        "trust-entry" => cmd_trust_entry(&args),
        "trust-add" => cmd_trust_add(&args),
        "validate" => cmd_validate(&args),
        "pack" => cmd_pack(&args),
        "sign" => cmd_sign(&args),
        "verify" => cmd_verify(&args),
        "revoke" => cmd_revoke(&args),
        "help" | "--help" | "-h" => Ok(USAGE.to_string()),
        other => Err(format!("unknown command '{other}'\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addon_pkg::testkit::temp_dir;

    fn run_ok(args: &[&str]) -> String {
        let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        run(&argv).unwrap_or_else(|e| panic!("{args:?} failed: {e}"))
    }

    fn run_err(args: &[&str]) -> String {
        let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        run(&argv).unwrap_err()
    }

    fn p(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    fn source_dir(id: &str, version: &str) -> crate::addon_pkg::testkit::TempDir {
        let dir = temp_dir("cli-src");
        std::fs::create_dir_all(dir.join("web")).unwrap();
        std::fs::write(dir.join("web/index.html"), "<html>cli</html>").unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"schema_version":2,"id":"{id}","name":"CLI add-on","version":"{version}","components":[{{"type":"widget","id":"w","entry":"web/index.html"}}]}}"#),
        )
        .unwrap();
        dir
    }

    #[test]
    fn full_workflow_keygen_trust_pack_sign_verify() {
        let work = temp_dir("cli-flow");
        let keys = work.join("keys");
        let out = run_ok(&["keygen", "--local", "--out-dir", p(&keys), "--name", "me", "--prefix", "acme"]);
        assert!(out.contains("tier=local") && out.contains("trust.json"));
        let trust_dir = work.join("trust");
        std::fs::create_dir_all(&trust_dir).unwrap();
        let trust_file = trust_dir.join("trust.json");
        run_ok(&["trust-add", "--trust-file", p(&trust_file), "--pub", p(&keys.join("me.pub")), "--label", "me", "--tier", "local", "--prefix", "acme"]);
        assert!(run_err(&["trust-add", "--trust-file", p(&trust_file), "--pub", p(&keys.join("me.pub")), "--label", "me", "--tier", "local", "--prefix", "acme"]).contains("already"));

        let src = source_dir("acme.cli", "1.0.0");
        assert!(run_ok(&["validate", p(&src)]).starts_with("ok: acme.cli 1.0.0"));
        let package = work.join("acme.scpkg");
        let packed = run_ok(&["pack", p(&src), "-o", p(&package)]);
        assert!(packed.contains("UNSIGNED"));
        assert!(run_err(&["verify", p(&package), "--trust-dir", p(&trust_dir)]).contains("[unsigned]"));
        run_ok(&["sign", p(&package), "--key", p(&keys.join("me.key"))]);
        let verified = run_ok(&["verify", p(&package), "--trust-dir", p(&trust_dir), "--server-version", "0.1.10"]);
        assert!(verified.contains("VERIFIED acme.cli 1.0.0") && verified.contains("tier:   local"));
        // The tier filter and a wrong key prefix are enforced by the CLI too.
        assert!(run_err(&["verify", p(&package), "--trust-dir", p(&trust_dir), "--tier", "first_party"]).contains("[tier_not_allowed]"));
        assert!(run_ok(&["validate", p(&package)]).starts_with("ok:"));
        // Packing again to the same output is refused; pack --key signs in one step.
        assert!(run_err(&["pack", p(&src), "-o", p(&package)]).contains("already exists"));
        let signed_once = work.join("one-step.scpkg");
        run_ok(&["pack", p(&src), "-o", p(&signed_once), "--key", p(&keys.join("me.key")), "--signed-at", "2026-12-02T12:00:00Z"]);
        assert!(run_ok(&["verify", p(&signed_once), "--trust-dir", p(&trust_dir)]).contains("VERIFIED"));
    }

    #[test]
    fn revoke_command_writes_a_list_the_verifier_honours() {
        let work = temp_dir("cli-revoke");
        let keys = work.join("keys");
        run_ok(&["keygen", "--out-dir", p(&keys), "--name", "root"]);
        run_ok(&["keygen", "--out-dir", p(&keys), "--name", "dev"]);
        let trust_dir = work.join("trust");
        std::fs::create_dir_all(&trust_dir).unwrap();
        let trust_file = trust_dir.join("trust.json");
        run_ok(&["trust-add", "--trust-file", p(&trust_file), "--pub", p(&keys.join("root.pub")), "--label", "root", "--tier", "first_party", "--prefix", "acme", "--root"]);
        run_ok(&["trust-add", "--trust-file", p(&trust_file), "--pub", p(&keys.join("dev.pub")), "--label", "dev", "--tier", "third_party", "--prefix", "acme"]);
        let src = source_dir("acme.cli", "1.0.0");
        let package = work.join("a.scpkg");
        run_ok(&["pack", p(&src), "-o", p(&package), "--key", p(&keys.join("dev.key"))]);
        assert!(run_ok(&["verify", p(&package), "--trust-dir", p(&trust_dir)]).contains("VERIFIED"));
        run_ok(&["revoke", "--key", p(&keys.join("root.key")), "-o", p(&trust_dir), "--serial", "4", "--revoke-version", "acme.cli@1.0.0"]);
        assert!(run_err(&["verify", p(&package), "--trust-dir", p(&trust_dir)]).contains("[revoked_version]"));
    }

    #[test]
    fn cli_refuses_unsafe_inputs() {
        let work = temp_dir("cli-bad");
        let keys = work.join("keys");
        run_ok(&["keygen", "--out-dir", p(&keys), "--name", "k"]);
        // keygen never overwrites an existing key.
        assert!(run_err(&["keygen", "--out-dir", p(&keys), "--name", "k"]).contains("create key file"));
        assert!(run_err(&["keygen", "--out-dir", p(&keys), "--name", "../evil"]).contains("--name"));
        // A private key readable by others is refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let key = keys.join("k.key");
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
            let src = source_dir("acme.cli", "1.0.0");
            let err = run_err(&["pack", p(&src), "-o", p(&work.join("x.scpkg")), "--key", p(&key)]);
            assert!(err.contains("readable by group or others"), "{err}");
        }
        // A source directory with a symlink is rejected.
        #[cfg(unix)]
        {
            let src = source_dir("acme.cli", "1.0.0");
            std::os::unix::fs::symlink("/etc/passwd", src.join("web/evil")).unwrap();
            assert!(run_err(&["validate", p(&src)]).contains("symbolic link"));
        }
        assert!(run_err(&["trust-entry", "--pub", p(&keys.join("k.pub")), "--label", "x", "--tier", "third_party", "--prefix", "*"]).contains("'*'"));
        assert!(run_err(&["nope"]).contains("unknown command"));
        assert!(run_err(&[]).contains("usage"));
        assert!(run_ok(&["help"]).contains("usage"));
    }
}

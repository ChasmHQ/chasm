//! Network profiles at runtime: the identity the node actually runs, the
//! source chain id read, and the marker that lets a failed network switch
//! fall back to the previous profile.
use crate::config::NetworkSettings;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What the running node forks, pinned at boot. Its `key()` tags saved data
/// with its network from N2 on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NetworkIdentity {
    /// Active profile id, empty for the built-in local chain.
    pub profile_id: String,
    /// Chain id of the forked network; none on a local chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_chain_id: Option<u64>,
    /// The block actually forked (a `latest` fork pins the boot block).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_block: Option<u64>,
    /// Hash that anchors the fork: the fork block's hash, when the node
    /// reports one. An earlier saved state with a different anchor is from
    /// another point of the chain and is rejected when restored (N3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_hash: Option<String>,
    /// The chain id the workspace node reports; 31337 unless the profile
    /// runs its source chain id.
    pub execution_chain_id: u64,
}

impl NetworkIdentity {
    /// Stable tag for saved data: `profile:chain:block`. The chain part is
    /// the source chain id, or 0 for a local chain; the block part is the
    /// forked block, or 0 when unknown.
    pub fn key(&self) -> String {
        let chain = self.source_chain_id.map(|id| id.to_string()).unwrap_or_else(|| "0".into());
        let block = self.fork_block.map(|block| block.to_string()).unwrap_or_else(|| "0".into());
        let profile = if self.profile_id.is_empty() { "local" } else { &self.profile_id };
        format!("{profile}:{chain}:{block}")
    }

    /// The compact tag saved inside data files.
    pub fn tag(&self) -> NetworkTag {
        let session = self.anchor_hash.as_deref().filter(|hash| self.source_chain_id.is_none() && self.fork_block.is_none() && valid_hash(hash)).map(|hash| hash[2..10].to_ascii_lowercase());
        NetworkTag { profile: self.profile_id.clone(), chain: self.source_chain_id, fork_block: self.fork_block, session }
    }
}

/// The network an artifact was made on, saved inside history entries, trace
/// files and macro definitions. Untagged data predates profiles.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NetworkTag {
    /// Active profile id, empty for the built-in local chain.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// Source chain id; none on a local chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<u64>,
    /// The block actually forked when it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_block: Option<u64>,
    /// First hex digits of the anchor hash. A local chain's genesis changes
    /// on every start, so local transaction hashes that repeat across
    /// restarts still get distinct trace files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

impl NetworkTag {
    /// Parse back a tag from the `profile:chain:block` key that `key()` and
    /// saved entries use.
    pub fn from_key(key: &str) -> Option<Self> {
        let mut parts = key.split(':');
        let profile = parts.next()?.to_string();
        let chain = parts.next()?.parse::<u64>().ok();
        let fork_block = parts.next()?.parse::<u64>().ok();
        Some(Self { profile: if profile == "local" { String::new() } else { profile }, chain: chain.filter(|chain| *chain != 0), fork_block: fork_block.filter(|block| *block != 0), session: None })
    }

    /// Whether this tag names a different network than the one running.
    /// Untagged data is old, not foreign.
    pub fn is_foreign(&self, current: Option<&NetworkIdentity>) -> bool {
        match current {
            None => false,
            Some(identity) => self.profile != identity.profile_id || self.chain != identity.source_chain_id,
        }
    }

    /// File-name-safe prefix: `local` or `mainnet-21000000`.
    pub fn slug(&self) -> String {
        let profile = if self.profile.is_empty() { "local".to_string() } else { self.profile.clone() };
        let base = match self.fork_block {
            Some(block) => format!("{profile}-{block}"),
            None => profile,
        };
        match &self.session {
            Some(session) => format!("{base}-{session}"),
            None => base,
        }
    }

    /// One line for lists: the chain, else "local chain".
    pub fn describe(&self) -> String {
        match self.chain {
            Some(chain) => {
                let block = self.fork_block.map(|block| format!(" @ {block}")).unwrap_or_default();
                let profile = if self.profile.is_empty() { String::new() } else { format!("{} · ", self.profile) };
                format!("{profile}{}{block}", super::toolchain::chain_name(chain))
            }
            None => "the local chain".into(),
        }
    }
}

/// The signer choice of a saved profile: never a key, never a keystore.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignerChoice {
    DevAccount { index: u8 },
    Impersonate { address: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointRevision {
    Unknown,
    Missing,
    Present([u8; 32]),
}

impl CheckpointRevision {
    fn from_bytes(bytes: &[u8]) -> Self {
        Self::Present(ethers::utils::keccak256(bytes))
    }
}

/// The state saved for one profile while its node ran, under
/// `.chasm/networks/<id>/`. Switching away writes it; switching back with
/// `resume` restores what the saved identity matches.
#[derive(Debug)]
pub struct SavedProfile {
    pub revision: CheckpointRevision,
    pub legacy_format: bool,
    pub identity: NetworkIdentity,
    pub state: String,
    /// Deployments of that network: (contract name, address).
    pub deployments: Vec<(String, String)>,
    /// Bound tabs at save time: (contract name, address).
    pub tabs: Vec<(String, String)>,
    pub signer: Option<SignerChoice>,
    /// None for a v1/v2 checkpoint; its provenance cannot be inferred from names.
    pub artifact_bindings: Option<SavedArtifactBindings>,
}

/// What boot does with a profile's saved state.
#[derive(Debug)]
pub enum LoadOutcome {
    /// Nothing was saved for this profile.
    None,
    Restored { saved: SavedProfile, moved_blocks: bool },
    /// The saved state belongs to another chain point. Kept for callers that treat
    /// such a checkpoint as rejected; boot now defers instead of moving files.
    Rejected { reason: String },
    /// Nothing was restored or moved; the caller must not overwrite the saved files.
    Deferred { reason: String },
}

const STATE_FORMAT: &str = "chasm-profile/2";
const ARTIFACT_STATE_FORMAT: &str = "chasm-profile/3";
const LEGACY_FORMAT: &str = "chasm-profile/1";

fn profile_name(id: &str) -> Result<&str, String> {
    if id.is_empty() { return Ok("local"); }
    if id.len() > 40 || !id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
        || matches!(id, "con" | "prn" | "aux" | "nul")
        || id.strip_prefix("com").or_else(|| id.strip_prefix("lpt")).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")) {
        return Err("Invalid network profile folder name.".into());
    }
    Ok(id)
}

fn regular_file(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    let linked = std::os::windows::fs::MetadataExt::file_attributes(meta)
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT != 0;
    #[cfg(not(windows))]
    let linked = meta.file_type().is_symlink();
    meta.is_file() && !linked
}

fn checked_entry(path: &Path, directory: bool) -> Result<bool, String> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    #[cfg(windows)]
    let linked = std::os::windows::fs::MetadataExt::file_attributes(&meta)
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT != 0;
    #[cfg(not(windows))]
    let linked = meta.file_type().is_symlink();
    if linked || (directory && !meta.is_dir()) || (!directory && !regular_file(&meta)) {
        return Err(format!("Unexpected file type or link at {}.", path.display()));
    }
    Ok(true)
}

// Open the final component without following a link even if it changes after
// checked_entry. Ancestor replacement still needs handle-relative traversal to
// defend against an adversarial process; these checks do not provide that.
fn raw_regular_open(path: &Path, create: bool, write: bool) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(write).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path).map_err(|error| error.to_string())
}

fn open_checked_regular(path: &Path, create: bool, write: bool) -> Result<std::fs::File, String> {
    let file = raw_regular_open(path, create, write)?;
    verify_open_file(path, &file)?;
    Ok(file)
}

#[cfg(windows)]
fn windows_file_id(file: &std::fs::File) -> Result<(u32, u64), String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(format!("Could not identify the opened file: {}", std::io::Error::last_os_error()));
    }
    Ok((info.dwVolumeSerialNumber, (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
}

/// Open an existing regular file read-only without following a final-component
/// symlink/reparse point. Callers must bound reads of untrusted file contents.
/// This does not pin ancestor directories against an adversarial process.
pub(super) fn regular_open(path: &Path) -> Result<std::fs::File, String> {
    if !checked_entry(path, false)? { return Err(format!("Missing file at {}.", path.display())); }
    open_checked_regular(path, false, false)
}

fn verify_open_file(path: &Path, file: &std::fs::File) -> Result<(), String> {
    let opened = file.metadata().map_err(|error| error.to_string())?;
    let named = path.symlink_metadata().map_err(|error| error.to_string())?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        opened.dev() == named.dev() && opened.ino() == named.ino()
    };
    #[cfg(windows)]
    let same = {
        let named_handle = raw_regular_open(path, false, false)?;
        let named_opened = named_handle.metadata().map_err(|error| error.to_string())?;
        regular_file(&named_opened) && windows_file_id(file)? == windows_file_id(&named_handle)?
    };
    #[cfg(not(any(unix, windows)))]
    let same = true;
    if !regular_file(&opened) || !regular_file(&named) || !same {
        return Err(format!("Unexpected file type or changed file at {}.", path.display()));
    }
    Ok(())
}

fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut file = regular_open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| error.to_string())?;
    verify_open_file(path, &file)?;
    Ok(bytes)
}

// No undocumented sidecar or candidate can be silently dropped or ignored by
// an automatic restore or a new checkpoint. Archives still preserve every byte.
fn check_checkpoint_contents(dir: &Path, legacy: bool, temp: Option<&Path>) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if temp == Some(entry.path().as_path()) { continue; }
        let name = entry.file_name();
        if name != "state.json" && name != "save.lock"
            && !(legacy && (name == "deployments.json" || name == "signer.json")) {
            return Err("The profile contains sidecars or candidate checkpoints that need explicit reconciliation.".into());
        }
        checked_entry(&entry.path(), false)?;
    }
    Ok(())
}

// Validate the JSON stream itself before decoding to Value: Value keeps only
// the last occurrence of a key, including in nested identity/metadata objects.
fn reject_duplicate_keys(bytes: &[u8]) -> Result<(), String> {
    struct UniqueJson;
    impl<'de> serde::Deserialize<'de> for UniqueJson {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            use serde::de::{MapAccess, SeqAccess, Visitor};
            struct UniqueVisitor;
            impl<'de> Visitor<'de> for UniqueVisitor {
                type Value = UniqueJson;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("JSON without duplicate keys") }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_string<E: serde::de::Error>(self, _: String) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniqueJson) }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<UniqueJson>()?.is_some() {}
                    Ok(UniqueJson)
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut keys = std::collections::HashSet::new();
                    while let Some(key) = map.next_key::<String>()? {
                        if !keys.insert(key) { return Err(serde::de::Error::custom("Duplicate JSON key.")); }
                        map.next_value::<UniqueJson>()?;
                    }
                    Ok(UniqueJson)
                }
            }
            deserializer.deserialize_any(UniqueVisitor)
        }
    }
    serde_json::from_slice::<UniqueJson>(bytes).map(|_| ()).map_err(|_| "Invalid or ambiguous checkpoint JSON.".into())
}

fn parse_exact_checkpoint<T: serde::de::DeserializeOwned + serde::Serialize>(bytes: &[u8]) -> Result<T, String> {
    reject_duplicate_keys(bytes)?;
    let file: T = serde_json::from_slice(bytes).map_err(|_| "Invalid or ambiguous checkpoint JSON.")?;
    let raw: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid checkpoint JSON.")?;
    if serde_json::to_value(&file).map_err(|error| error.to_string())? != raw {
        return Err("The checkpoint contains unrecognized data.".into());
    }
    Ok(file)
}

fn parse_modern_checkpoint(bytes: &[u8]) -> Result<SavedStateFile, String> {
    let file: SavedStateFile = parse_exact_checkpoint(bytes)?;
    if file.format != STATE_FORMAT { return Err("The checkpoint has another format.".into()); }
    Ok(file)
}

fn validate_artifact_bindings(bindings: &SavedArtifactBindings) -> Result<(), String> {
    let mut deployment_keys = std::collections::HashSet::new();
    for deployment in &bindings.deployments {
        if !deployment.artifact_id.as_ref().is_some_and(super::contract_state::ArtifactId::is_valid)
            || deployment.name.is_empty()
            || deployment.address.parse::<ethers::types::Address>().is_err()
            || !deployment_keys.insert((deployment.name.clone(), deployment.address.to_ascii_lowercase()))
            || deployment.tab_id.is_some() || deployment.tab_source.is_some() {
            return Err("The deployment bindings are missing, invalid or ambiguous.".into());
        }
    }
    let mut tab_ids = std::collections::HashSet::new();
    for tab in &bindings.tabs {
        if !tab.artifact_id.as_ref().is_some_and(super::contract_state::ArtifactId::is_valid)
            || tab.name.is_empty() || tab.address.parse::<ethers::types::Address>().is_err()
            || !tab.tab_id.as_deref().is_some_and(|id| !id.is_empty() && tab_ids.insert(id)) {
            return Err("The tab bindings need unique, explicit document and artifact identities.".into());
        }
        match tab.tab_source {
            Some(TabSource::Deployment) if bindings.deployments.iter().any(|deployment| {
                deployment.name == tab.name && deployment.address.eq_ignore_ascii_case(&tab.address)
                    && deployment.artifact_id == tab.artifact_id
            }) => {}
            Some(TabSource::Attachment) => {}
            _ => return Err("A tab needs explicit attachment or deployment provenance.".into()),
        }
    }
    Ok(())
}

fn parse_artifact_checkpoint(bytes: &[u8]) -> Result<ArtifactStateFile, String> {
    let file: ArtifactStateFile = parse_exact_checkpoint(bytes)?;
    if file.format != ARTIFACT_STATE_FORMAT { return Err("The checkpoint has another format.".into()); }
    validate_artifact_bindings(&SavedArtifactBindings {
        deployments: file.metadata.deployments.clone(), tabs: file.metadata.tabs.clone(),
    })?;
    Ok(file)
}

pub fn profile_dir(workspace: &Path, id: &str) -> Result<PathBuf, String> {
    checked_profile_dir(workspace, id, false)
}

fn checked_profile_dir(workspace: &Path, id: &str, create: bool) -> Result<PathBuf, String> {
    let name = profile_name(id)?;
    if !workspace.is_absolute() || workspace.components().any(|p| p == std::path::Component::ParentDir) {
        return Err("Invalid workspace folder.".into());
    }
    for ancestor in workspace.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !checked_entry(ancestor, true)? { return Err("Missing workspace folder.".into()); }
    }
    let mut dir = workspace.to_path_buf();
    for child in [".chasm", "networks", name] {
        dir.push(child);
        if !checked_entry(&dir, true)? && create {
            std::fs::create_dir(&dir).map_err(|error| error.to_string())?;
            checked_entry(&dir, true)?;
        }
    }
    Ok(dir)
}

/// Read errors count as saved work when deciding whether a clean fork needs confirmation.
pub fn has_saved_state(workspace: &Path, id: &str) -> bool {
    (|| -> Result<bool, String> {
        let dir = profile_dir(workspace, id)?;
        if !checked_entry(&dir, true)? { return Ok(false); }
        for entry in std::fs::read_dir(&dir).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            checked_entry(&entry.path(), false)?;
            if entry.file_name() != "save.lock" { return Ok(true); }
        }
        Ok(false)
    })().unwrap_or(true)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedStateFile {
    format: String,
    identity: NetworkIdentity,
    state: String,
    metadata: Option<CheckpointMetadata>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CheckpointMetadata {
    deployments: Vec<(String, String)>,
    tabs: Vec<(String, String)>,
    signer: Option<SignerChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabSource {
    Deployment,
    Attachment,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ArtifactBinding {
    pub name: String,
    pub address: String,
    pub artifact_id: Option<super::contract_state::ArtifactId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_source: Option<TabSource>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedArtifactBindings {
    pub deployments: Vec<ArtifactBinding>,
    pub tabs: Vec<ArtifactBinding>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ArtifactStateFile {
    format: String,
    identity: NetworkIdentity,
    state: String,
    metadata: ArtifactMetadata,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ArtifactMetadata {
    deployments: Vec<ArtifactBinding>,
    tabs: Vec<ArtifactBinding>,
    signer: Option<SignerChoice>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedDeploymentsFile {
    format: String,
    identity: NetworkIdentity,
    deployments: Vec<(String, String)>,
    tabs: Vec<(String, String)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSignerFile {
    format: String,
    identity: NetworkIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signer: Option<SignerChoice>,
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 66 && hash.strip_prefix("0x").is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn valid_dump(dump: &str) -> bool {
    dump.strip_prefix("0x").is_some_and(|hex| !hex.is_empty() && hex.len() % 2 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn identity_complete(identity: &NetworkIdentity, is_fork: bool) -> bool {
    if is_fork {
        identity.source_chain_id.is_some() && identity.fork_block.is_some() && identity.anchor_hash.as_deref().is_some_and(valid_hash)
    } else {
        identity.source_chain_id.is_none() && identity.fork_block.is_none() && identity.anchor_hash.as_deref().map_or(true, valid_hash)
    }
}

/// Move a profile's saved folder aside as `<id>.<label>-<timestamp>` and
/// return its name. Profile ids cannot contain `.`, so an archive never
/// collides with a profile.
pub fn archive_profile_state(workspace: &Path, id: &str, label: &str) -> Result<String, String> {
    let dir = profile_dir(workspace, id)?;
    if !matches!(label, "rejected" | "discarded") { return Err("Invalid archive label.".into()); }
    if !checked_entry(&dir, true)? { return Err("nothing to archive".into()); }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("{}.{label}-{stamp}", profile_name(id)?);
    let target = dir.with_file_name(&name);
    if checked_entry(&target, true)? { return Err("Archive destination already exists.".into()); }
    rename_without_replacing(&dir, &target).map_err(|error| error.to_string())?;
    Ok(name)
}

pub fn archive_for_fresh(workspace: &Path, id: &str) -> Result<Option<String>, String> {
    let dir = profile_dir(workspace, id)?;
    if !checked_entry(&dir, true)? { return Ok(None); }
    archive_profile_state(workspace, id, "discarded").map(Some)
}

pub fn restore_archived_profile(workspace: &Path, id: &str, archive: &str) -> Result<(), String> {
    let dir = profile_dir(workspace, id)?;
    let prefix = format!("{}.discarded-", profile_name(id)?);
    if !archive.strip_prefix(prefix.as_str()).is_some_and(|stamp| !stamp.is_empty() && stamp.len() <= 39 && stamp.bytes().all(|b| b.is_ascii_digit())) {
        return Err("Invalid archive name for this profile.".into());
    }
    let source = dir.with_file_name(archive);
    if !checked_entry(&source, true)? { return Err("The profile archive is missing.".into()); }
    if checked_entry(&dir, true)? { return Err("The profile folder already exists.".into()); }
    rename_without_replacing(&source, &dir).map_err(|error| error.to_string())
}

fn rename_without_replacing(source: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        let (source, target) = (wide(source), wide(target));
        // MoveFileW fails if the destination already exists, even if it is an empty folder.
        let ok = unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(source.as_ptr(), target.as_ptr()) };
        if ok != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let source = std::ffi::CString::new(source.as_os_str().as_bytes())?;
        let target = std::ffi::CString::new(target.as_os_str().as_bytes())?;
        #[cfg(target_os = "linux")]
        let status = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD, target.as_ptr(), libc::RENAME_NOREPLACE) };
        #[cfg(target_os = "macos")]
        let status = unsafe { libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) };
        if status == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (source, target);
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Non-overwriting directory rename is unavailable."))
    }
}

/// Publish a v2 fixture for compatibility tests; production writes only v3.
#[cfg(test)]
fn save_profile_state(workspace: &Path, id: &str, identity: &NetworkIdentity, state_hex: String, deployments: Vec<(String, String)>, tabs: Vec<(String, String)>, signer: Option<SignerChoice>) -> Result<(), String> {
    let dir = checked_profile_dir(workspace, id, true)?;
    let _lock = lock_profile(&dir)?;
    let is_fork = identity.source_chain_id.is_some() || identity.fork_block.is_some();
    let (temp, target) = prepare_profile_state(workspace, id, identity, is_fork, state_hex, deployments, tabs, signer)?;
    let expected = checkpoint_revision(&target)?;
    publish_profile_state(temp, target, identity, expected).map(|_| ())
}

#[cfg(test)]
fn prepare_profile_state(workspace: &Path, id: &str, identity: &NetworkIdentity, is_fork: bool, state_hex: String, deployments: Vec<(String, String)>, tabs: Vec<(String, String)>, signer: Option<SignerChoice>) -> Result<(tempfile::NamedTempFile, PathBuf), String> {
    if !valid_dump(&state_hex) { return Err("The node did not return a valid state dump.".into()); }
    if id != identity.profile_id { return Err("The running profile does not match the checkpoint folder.".into()); }
    if !identity_complete(identity, is_fork) { return Err("The running network identity is incomplete; no checkpoint was written.".into()); }
    let dir = checked_profile_dir(workspace, id, true)?;
    check_checkpoint_contents(&dir, false, None)?;
    let target = dir.join("state.json");
    let checkpoint = SavedStateFile {
        format: STATE_FORMAT.into(), identity: identity.clone(), state: state_hex,
        metadata: Some(CheckpointMetadata { deployments, tabs, signer }),
    };
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
    serde_json::to_writer(temp.as_file_mut(), &checkpoint).map_err(|error| error.to_string())?;
    temp.as_file().sync_all().map_err(|error| error.to_string())?;
    Ok((temp, target))
}

fn prepare_artifact_profile_state(workspace: &Path, id: &str, identity: &NetworkIdentity, is_fork: bool, state_hex: String, bindings: SavedArtifactBindings, signer: Option<SignerChoice>) -> Result<(tempfile::NamedTempFile, PathBuf), String> {
    if !valid_dump(&state_hex) { return Err("The node did not return a valid state dump.".into()); }
    validate_artifact_bindings(&bindings)?;
    if id != identity.profile_id || !identity_complete(identity, is_fork) {
        return Err("The running network identity is incomplete or does not match the folder.".into());
    }
    let dir = checked_profile_dir(workspace, id, true)?;
    check_checkpoint_contents(&dir, false, None)?;
    let checkpoint = ArtifactStateFile {
        format: ARTIFACT_STATE_FORMAT.into(), identity: identity.clone(), state: state_hex,
        metadata: ArtifactMetadata { deployments: bindings.deployments, tabs: bindings.tabs, signer },
    };
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
    serde_json::to_writer(temp.as_file_mut(), &checkpoint).map_err(|error| error.to_string())?;
    temp.as_file().sync_all().map_err(|error| error.to_string())?;
    Ok((temp, dir.join("state.json")))
}

fn checkpoint_revision(path: &Path) -> Result<CheckpointRevision, String> {
    if checked_entry(path, false)? {
        read_regular(path).map(|bytes| CheckpointRevision::from_bytes(&bytes))
    } else {
        Ok(CheckpointRevision::Missing)
    }
}

/// A format change never replaces its source; v1/v2 remain until an explicit,
/// non-destructive migration can reconcile their missing provenance.
fn publish_profile_state(temp: tempfile::NamedTempFile, target: PathBuf, identity: &NetworkIdentity, expected: CheckpointRevision) -> Result<CheckpointRevision, String> {
    if expected == CheckpointRevision::Unknown { return Err("The checkpoint revision was not observed at boot; no file was replaced.".into()); }
    check_checkpoint_contents(target.parent().ok_or("Missing checkpoint directory.")?, false, Some(temp.path()))?;
    let pending = read_regular(temp.path())?;
    let next_revision = CheckpointRevision::from_bytes(&pending);
    let present = checked_entry(&target, false)?;
    let existing_bytes = if present { Some(read_regular(&target).map_err(|error| format!("Could not read the existing checkpoint: {error}"))?) } else { None };
    let current = existing_bytes.as_ref().map_or(CheckpointRevision::Missing, |bytes| CheckpointRevision::from_bytes(bytes));
    if current != expected { return Err("The checkpoint changed since boot; no file was replaced. Save the latest state as a candidate before leaving.".into()); }
    let format = serde_json::from_slice::<Value>(&pending).ok()
        .and_then(|value| value.get("format")?.as_str().map(str::to_owned));
    if let Some(bytes) = existing_bytes {
        let existing = match format.as_deref() {
            Some(ARTIFACT_STATE_FORMAT) => {
                let file = parse_artifact_checkpoint(&bytes).map_err(|error| format!("{error} It was not overwritten and the latest state was not saved."))?;
                (file.identity, true)
            }
            Some(STATE_FORMAT) => {
                let file = parse_modern_checkpoint(&bytes).map_err(|error| format!("{error} It was not overwritten and the latest state was not saved."))?;
                (file.identity, file.metadata.is_some())
            }
            _ => return Err("Unknown checkpoint format; no file was replaced.".into()),
        };
        if !existing.1 || existing.0.profile_id != identity.profile_id
            || existing.0.execution_chain_id != identity.execution_chain_id
            || existing.0.source_chain_id != identity.source_chain_id
            || existing.0.fork_block != identity.fork_block
            || (identity.source_chain_id.is_some() && !existing.0.anchor_hash.as_deref().zip(identity.anchor_hash.as_deref())
                .is_some_and(|(old, now)| valid_hash(old) && valid_hash(now) && old.eq_ignore_ascii_case(now))) {
            return Err("The existing checkpoint has different provenance; it was not overwritten and the latest state was not saved.".into());
        }
    }
    temp.persist(target).map_err(|error| format!("Could not publish the checkpoint; the latest state was not saved: {error}"))?;
    Ok(next_revision)
}

/// Serializes checkpoint writers across Chasm processes. The OS drops the lock
/// when the handle closes, so a crashed writer cannot leave it held.
#[derive(Debug)]
struct ProfileLock(std::fs::File);

fn lock_profile(dir: &Path) -> Result<ProfileLock, String> {
    lock_profile_mode(dir, false)
}

fn lock_profile_read(dir: &Path) -> Result<ProfileLock, String> {
    lock_profile_mode(dir, true)
}

fn lock_profile_mode(dir: &Path, shared: bool) -> Result<ProfileLock, String> {
    let path = dir.join("save.lock");
    let exists = checked_entry(&path, false)?;
    // Existing locks need only read access for a shared reader. If none exists,
    // bootstrap one when possible; an unwritable directory stays deferred.
    let file = if shared && exists { regular_open(&path) } else { open_checked_regular(&path, true, true) }
        .map_err(|error| format!("Could not open the checkpoint lock: {error}"))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
        use windows_sys::Win32::Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY};
        use windows_sys::Win32::System::IO::OVERLAPPED;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        let flags = LOCKFILE_FAIL_IMMEDIATELY | if shared { 0 } else { LOCKFILE_EXCLUSIVE_LOCK };
        let locked = unsafe {
            LockFileEx(file.as_raw_handle() as _, flags, 0, u32::MAX, u32::MAX, &mut overlapped)
        };
        if locked == 0 {
            let error = std::io::Error::last_os_error();
            return Err(if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
                "Another Chasm instance is saving this profile; the latest state was not saved.".into()
            } else {
                format!("Could not lock the checkpoint: {error}")
            });
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let mode = if shared { libc::LOCK_SH } else { libc::LOCK_EX };
        if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
            return Err("Another Chasm instance is saving this profile; the latest state was not saved.".into());
        }
    }
    verify_open_file(&path, &file)?;
    Ok(ProfileLock(file))
}

/// Dump and save the state of the profile that runs now, so switching back
/// (or reopening the project) can resume. Called before a switch and on
/// close. Skipped — never overwriting — while the profile's saved state is
/// held back (its identity was unknown at boot) or the identity is still
/// incomplete. Returns whether anything was written.
pub async fn save_running_profile(held: &std::sync::Arc<std::sync::Mutex<super::session::DesktopState>>) -> Result<bool, String> {
    save_running_profile_with_dump(held, |rpc| async move { dump_node_state(&rpc).await }).await
}

static PROFILE_SAVE_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn save_running_profile_with_dump<F, Fut>(held: &std::sync::Arc<std::sync::Mutex<super::session::DesktopState>>, dump: F) -> Result<bool, String>
where F: FnOnce(String) -> Fut, Fut: std::future::Future<Output = Result<String, String>> {
    let _save_guard = PROFILE_SAVE_GATE.lock().await;
    let (workspace, workspace_epoch, network_epoch, profile, identity, rpc, is_local, bindings, signer, expected) = {
        let state = held.lock().unwrap();
        if !state.workspace_ready {
            return Ok(false);
        }
        let Some(identity) = state.network_identity.clone() else { return Ok(false) };
        if state.profile_state_held {
            return Err("The checkpoint is held; the latest state was not saved and the existing files were not changed.".into());
        }
        if state.profile_state_saved {
            return Ok(false);
        }
        if !identity_complete(&identity, !state.network.is_local()) {
            return Err("the running network identity is incomplete; the previous checkpoint was not changed".into());
        }
        profile_name(&state.network.profile_id)?;
        let expected = state.checkpoint_revision;
        if expected == CheckpointRevision::Unknown {
            return Err("The checkpoint revision was not observed at boot; no file was replaced.".into());
        }
        (state.workspace.clone(), state.workspace_epoch, state.network_epoch, state.network.profile_id.clone(), identity, state.rpc.clone(), state.network.is_local(), state.current_artifact_bindings(), state.saved_signer(), expected)
    };
    let dir = checked_profile_dir(&workspace, &profile, true)?;
    let lock = lock_profile(&dir)?;
    let state_hex = dump(rpc.clone()).await?;
    if !valid_dump(&state_hex) { return Err("The node did not return a valid state dump.".into()); }
    let mut state = held.lock().unwrap();
    if !state.workspace_ready || state.workspace != workspace || state.workspace_epoch != workspace_epoch
        || state.network_epoch != network_epoch || state.network.profile_id != profile || state.network.is_local() != is_local
        || state.network_identity.as_ref() != Some(&identity) || state.rpc != rpc
        || state.profile_state_saved || state.profile_state_held || state.checkpoint_revision != expected
        || state.current_artifact_bindings() != bindings || state.saved_signer() != signer {
        return Err("the running profile changed during save; the previous checkpoint was not changed".into());
    }
    // The lock serializes cooperating Chasm processes, not arbitrary writers.
    verify_open_file(&dir.join("save.lock"), &lock.0)?;
    if checked_profile_dir(&workspace, &profile, false)? != dir {
        return Err("The profile folder changed during save; no checkpoint was written.".into());
    }
    let published = prepare_artifact_profile_state(&workspace, &profile, &identity, !is_local, state_hex.clone(), bindings.clone(), signer.clone())
        .and_then(|(temp, target)| publish_profile_state(temp, target, &identity, expected));
    match published {
        Ok(revision) => {
            state.checkpoint_revision = revision;
            Ok(true)
        }
        Err(error) => {
            state.profile_state_held = true;
            match write_candidate(&dir, identity, state_hex, bindings, signer) {
                Ok(path) => Err(format!("{error} The latest state was saved as a candidate at {} and will not be restored automatically.", path.display())),
                Err(candidate_error) => Err(format!("{error} The latest state could not be saved as a candidate: {candidate_error}")),
            }
        }
    }
}

const CANDIDATE_FORMAT: &str = "chasm-profile/candidate-1";

#[derive(serde::Serialize)]
struct CandidateStateFile {
    format: &'static str,
    identity: NetworkIdentity,
    state: String,
    metadata: CheckpointMetadata,
    artifact_bindings: SavedArtifactBindings,
}

fn write_candidate(dir: &Path, identity: NetworkIdentity, state_hex: String, bindings: SavedArtifactBindings, signer: Option<SignerChoice>) -> Result<PathBuf, String> {
    if !valid_dump(&state_hex) { return Err("The node did not return a valid state dump; no candidate was written.".into()); }
    let deployments = bindings.deployments.iter().map(|item| (item.name.clone(), item.address.clone())).collect();
    let tabs = bindings.tabs.iter().map(|item| (item.name.clone(), item.address.clone())).collect();
    let candidate = CandidateStateFile {
        format: CANDIDATE_FORMAT, identity, state: state_hex,
        metadata: CheckpointMetadata { deployments, tabs, signer }, artifact_bindings: bindings,
    };
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|error| error.to_string())?;
    serde_json::to_writer(temp.as_file_mut(), &candidate).map_err(|error| error.to_string())?;
    temp.as_file().sync_all().map_err(|error| error.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0);
    let mut copy = 1u32;
    loop {
        let path = dir.join(format!("state.candidate-{stamp}-{copy}.json"));
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                temp = error.file;
                copy = copy.checked_add(1).ok_or("Too many candidate checkpoints; no file was replaced.")?;
            }
            Err(error) => return Err(format!("Could not write the candidate checkpoint: {}", error.error)),
        }
    }
}

/// Writes the running state beside a held checkpoint without touching it.
/// The file is never loaded automatically; it exists so leaving a held profile
/// does not discard the latest chain state.
pub async fn save_held_candidate(held: &std::sync::Arc<std::sync::Mutex<super::session::DesktopState>>) -> Result<PathBuf, String> {
    save_held_candidate_with_dump(held, |rpc| async move { dump_node_state(&rpc).await }).await
}

async fn save_held_candidate_with_dump<F, Fut>(held: &std::sync::Arc<std::sync::Mutex<super::session::DesktopState>>, dump: F) -> Result<PathBuf, String>
where F: FnOnce(String) -> Fut, Fut: std::future::Future<Output = Result<String, String>> {
    let _save_guard = PROFILE_SAVE_GATE.lock().await;
    let (workspace, workspace_epoch, network_epoch, profile, identity, rpc, bindings, signer) = {
        let state = held.lock().unwrap();
        if !state.workspace_ready { return Err("The workspace is not ready to save.".into()); }
        let Some(identity) = state.network_identity.clone() else { return Err("The network identity is unknown; no candidate was written.".into()) };
        if !state.profile_state_held { return Err("No held checkpoint needs a candidate.".into()); }
        if !identity_complete(&identity, !state.network.is_local()) {
            return Err("The running network identity is incomplete; no candidate was written.".into());
        }
        profile_name(&state.network.profile_id)?;
        if identity.profile_id != state.network.profile_id { return Err("The running profile does not match the candidate folder.".into()); }
        (state.workspace.clone(), state.workspace_epoch, state.network_epoch, state.network.profile_id.clone(), identity, state.rpc.clone(), state.current_artifact_bindings(), state.saved_signer())
    };
    let dir = checked_profile_dir(&workspace, &profile, true)?;
    let lock = lock_profile(&dir)?;
    let state_hex = dump(rpc.clone()).await?;
    if !valid_dump(&state_hex) { return Err("The node did not return a valid state dump; no candidate was written.".into()); }
    let state = held.lock().unwrap();
    if !state.workspace_ready || state.workspace != workspace || state.workspace_epoch != workspace_epoch
        || state.network_epoch != network_epoch || state.network.profile_id != profile || !state.profile_state_held
        || state.network_identity.as_ref() != Some(&identity) || state.rpc != rpc
        || state.current_artifact_bindings() != bindings || state.saved_signer() != signer {
        return Err("the running profile changed during save; no candidate was written".into());
    }
    if checked_profile_dir(&workspace, &profile, false)? != dir {
        return Err("The profile folder changed during the candidate save.".into());
    }
    verify_open_file(&dir.join("save.lock"), &lock.0)?;
    write_candidate(&dir, identity, state_hex, bindings, signer)
}

/// Read a checkpoint and compare its source chain and anchor with the running node.
/// A changed fork height needs additional validation before any state is loaded.
pub fn load_profile_state(workspace: &Path, id: &str, current: &NetworkIdentity, is_fork: bool) -> LoadOutcome {
    load_profile_with_archive(workspace, id, current, is_fork)
}

fn load_profile_with_archive(workspace: &Path, id: &str, current: &NetworkIdentity, is_fork: bool) -> LoadOutcome {
    let (saved, _legacy) = match read_checkpoint(workspace, id) {
        Ok(Some(checkpoint)) => checkpoint,
        Ok(None) => return LoadOutcome::None,
        Err(reason) => return held(reason),
    };
    if current.profile_id != id || saved.identity.profile_id != id {
        return held("The checkpoint does not match its profile folder.".into());
    }
    if !identity_complete(current, is_fork) {
        return held("The node's network identity is incomplete. Retry the connection and reopen the project to restore it.".into());
    }
    let old = &saved.identity;
    if old.execution_chain_id != current.execution_chain_id {
        return held("The saved execution chain ID does not match the running node.".into());
    }
    let saved_is_fork = is_fork || old.source_chain_id.is_some() || old.fork_block.is_some();
    if !identity_complete(old, saved_is_fork) {
        return held("The saved network identity is incomplete.".into());
    }
    // A checkpoint from another chain or fork point is never moved or overwritten
    // at boot: the profile starts clean and the files stay where they are.
    let reject = |why: String| held(why);
    if old.source_chain_id != current.source_chain_id {
        let from = old.source_chain_id.map(super::toolchain::chain_name).unwrap_or_else(|| "the local chain".into());
        let to = current.source_chain_id.map(super::toolchain::chain_name).unwrap_or_else(|| "the local chain".into());
        return reject(format!("Saved state for this profile is from {from}, but the node runs {to}."));
    }
    let moved_blocks = old.fork_block != current.fork_block;
    if let (Some(previous), Some(now), true) = (&old.anchor_hash, &current.anchor_hash, is_fork) {
        if !moved_blocks && !previous.eq_ignore_ascii_case(now) {
            return reject("Saved state is anchored to a different block hash at the same height.".into());
        }
    }
    LoadOutcome::Restored { saved, moved_blocks }
}

fn held(reason: String) -> LoadOutcome {
    LoadOutcome::Deferred { reason: format!("{reason} The saved files are held and will not be overwritten.") }
}

fn read_checkpoint(workspace: &Path, id: &str) -> Result<Option<(SavedProfile, bool)>, String> {
    read_checkpoint_with_policy(workspace, id, false, true)
}

fn read_checkpoint_with_policy(workspace: &Path, id: &str, allow_unowned: bool, take_lock: bool) -> Result<Option<(SavedProfile, bool)>, String> {
    fn read<T: serde::de::DeserializeOwned + serde::Serialize>(dir: &Path, name: &str) -> Result<T, String> {
        let bytes = read_regular(&dir.join(name)).map_err(|error| format!("Could not read {name}: {error}"))?;
        parse_exact_checkpoint(&bytes).map_err(|_| format!("Invalid or ambiguous checkpoint in {name}."))
    }
    let dir = profile_dir(workspace, id)?;
    if !checked_entry(&dir, true)? { return Ok(None); }
    let lock = if take_lock { Some(lock_profile_read(&dir)?) } else { None };
    if !checked_entry(&dir.join("state.json"), false)? {
        if !allow_unowned { check_checkpoint_contents(&dir, false, None)?; }
        return Ok(None);
    }
    let bytes = read_regular(&dir.join("state.json"))?;
    let revision = CheckpointRevision::from_bytes(&bytes);
    let format = serde_json::from_slice::<Value>(&bytes).ok()
        .and_then(|value| value.get("format")?.as_str().map(str::to_owned));
    let legacy = format.as_deref() == Some(LEGACY_FORMAT);
    if !allow_unowned { check_checkpoint_contents(&dir, legacy, None)?; }
    let artifact = if format.as_deref() == Some(ARTIFACT_STATE_FORMAT) { Some(parse_artifact_checkpoint(&bytes)?) } else { None };
    let file: SavedStateFile = if legacy {
        reject_duplicate_keys(&bytes)?;
        let file: SavedStateFile = serde_json::from_slice(&bytes).map_err(|_| "Invalid legacy checkpoint in state.json.")?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid legacy checkpoint JSON.")?;
        let mut normalized = serde_json::to_value(&file).map_err(|error| error.to_string())?;
        if raw.get("metadata").is_none() { normalized.as_object_mut().unwrap().remove("metadata"); }
        if normalized != raw { return Err("The legacy checkpoint has unrecognized data.".into()); }
        file
    } else if let Some(artifact) = &artifact {
        SavedStateFile { format: artifact.format.clone(), identity: artifact.identity.clone(), state: artifact.state.clone(), metadata: None }
    } else {
        parse_modern_checkpoint(&bytes)?
    };
    if !valid_dump(&file.state) { return Err("The saved node dump is incomplete.".into()); }
    let metadata = if legacy {
        let deployments: SavedDeploymentsFile = read(&dir, "deployments.json")?;
        let signer: SavedSignerFile = read(&dir, "signer.json")?;
        if deployments.format != LEGACY_FORMAT || signer.format != LEGACY_FORMAT || deployments.identity != file.identity || signer.identity != file.identity {
            return Err("The legacy checkpoint files do not describe the same network.".into());
        }
        CheckpointMetadata { deployments: deployments.deployments, tabs: deployments.tabs, signer: signer.signer }
    } else if let Some(artifact) = &artifact {
        CheckpointMetadata {
            deployments: artifact.metadata.deployments.iter().map(|item| (item.name.clone(), item.address.clone())).collect(),
            tabs: artifact.metadata.tabs.iter().map(|item| (item.name.clone(), item.address.clone())).collect(),
            signer: artifact.metadata.signer.clone(),
        }
    } else {
        file.metadata.ok_or("The checkpoint has no metadata.")?
    };
    if let Some(lock) = &lock { verify_open_file(&dir.join("save.lock"), &lock.0)?; }
    let artifact_bindings = artifact.map(|file| SavedArtifactBindings { deployments: file.metadata.deployments, tabs: file.metadata.tabs });
    Ok(Some((SavedProfile { revision, legacy_format: legacy, identity: file.identity, state: file.state, deployments: metadata.deployments, tabs: metadata.tabs, signer: metadata.signer, artifact_bindings }, legacy)))
}

#[derive(Debug)]
pub enum ReconciliationStatus {
    Missing,
    Ready { revision: CheckpointRevision, format: &'static str, identity: NetworkIdentity, deployments: usize, tabs: usize },
    Held { reason: String },
}

/// Inspect only the named source files. Unowned files and earlier candidates remain untouched.
pub fn checkpoint_reconciliation_status(workspace: &Path, id: &str) -> ReconciliationStatus {
    let inspected = (|| -> Result<Option<(SavedProfile, CheckpointRevision)>, String> {
        let dir = profile_dir(workspace, id)?;
        if !checked_entry(&dir, true)? { return Ok(None); }
        let lock = lock_profile_read(&dir)?;
        let saved = read_checkpoint_with_policy(workspace, id, true, false)?.map(|(saved, _)| saved);
        let revision = saved.as_ref().map(|saved| reconciliation_revision(&reconciliation_source_bytes(&dir, saved.legacy_format)?, saved.legacy_format)).transpose()?;
        verify_open_file(&dir.join("save.lock"), &lock.0)?;
        Ok(saved.zip(revision))
    })();
    match inspected {
        Ok(None) if has_saved_state(workspace, id) => ReconciliationStatus::Held { reason: "The profile has files but no source state.json to reconcile.".into() },
        Ok(None) => ReconciliationStatus::Missing,
        Ok(Some((saved, revision))) => {
            if saved.identity.profile_id != id || !identity_complete(&saved.identity, saved.identity.source_chain_id.is_some() || saved.identity.fork_block.is_some()) {
                return ReconciliationStatus::Held { reason: "The saved identity is incomplete or belongs to another profile.".into() };
            }
            let format = if saved.legacy_format { LEGACY_FORMAT } else if saved.artifact_bindings.is_some() { ARTIFACT_STATE_FORMAT } else { STATE_FORMAT };
            ReconciliationStatus::Ready { revision, format, identity: saved.identity, deployments: saved.deployments.len(), tabs: saved.tabs.len() }
        }
        Err(reason) => ReconciliationStatus::Held { reason },
    }
}

fn reconciliation_source_bytes(dir: &Path, legacy: bool) -> Result<Vec<Vec<u8>>, String> {
    let names: &[&str] = if legacy { &["state.json", "deployments.json", "signer.json"] } else { &["state.json"] };
    names.iter().map(|name| read_regular(&dir.join(name))).collect()
}

fn reconciliation_revision(files: &[Vec<u8>], legacy: bool) -> Result<CheckpointRevision, String> {
    if !legacy { return files.first().map(|bytes| CheckpointRevision::from_bytes(bytes)).ok_or("Missing source state.json.".into()); }
    if files.len() != 3 { return Err("Missing legacy checkpoint sidecars.".into()); }
    let mut digests = LEGACY_FORMAT.as_bytes().to_vec();
    for bytes in files { digests.extend_from_slice(&ethers::utils::keccak256(bytes)); }
    Ok(CheckpointRevision::from_bytes(&digests))
}

/// Produce a separately named v3 candidate from explicit, ordered bindings.
/// Nothing promotes the candidate to state.json; even unknown sidecars stay in place.
pub fn reconcile_checkpoint(workspace: &Path, id: &str, expected: CheckpointRevision, bindings: SavedArtifactBindings) -> Result<PathBuf, String> {
    if matches!(expected, CheckpointRevision::Unknown | CheckpointRevision::Missing) {
        return Err("Reconciliation requires the observed source checkpoint revision.".into());
    }
    let dir = profile_dir(workspace, id)?;
    if !checked_entry(&dir, true)? { return Err("The profile checkpoint is missing.".into()); }
    let lock = lock_profile(&dir)?;
    let source = read_regular(&dir.join("state.json"))?;
    let legacy = serde_json::from_slice::<Value>(&source).ok()
        .and_then(|value| value.get("format")?.as_str().map(|format| format == LEGACY_FORMAT)).unwrap_or(false);
    let before = reconciliation_source_bytes(&dir, legacy)?;
    if reconciliation_revision(&before, legacy)? != expected {
        return Err("The checkpoint changed since inspection; no candidate was written.".into());
    }
    let (saved, _) = read_checkpoint_with_policy(workspace, id, true, false)?.ok_or("The profile checkpoint is missing.")?;
    if before != reconciliation_source_bytes(&dir, legacy)? || saved.revision != CheckpointRevision::from_bytes(&source) {
        return Err("The source checkpoint changed during reconciliation; no candidate was written.".into());
    }
    if saved.identity.profile_id != id || !identity_complete(&saved.identity, saved.identity.source_chain_id.is_some() || saved.identity.fork_block.is_some()) {
        return Err("The source identity is incomplete or belongs to another profile.".into());
    }
    validate_artifact_bindings(&bindings)?;
    let ordered_matches = |source: &[(String, String)], items: &[ArtifactBinding]| {
        source.iter().map(|(name, address)| (name.as_str(), address.as_str()))
            .eq(items.iter().map(|item| (item.name.as_str(), item.address.as_str())))
    };
    if !ordered_matches(&saved.deployments, &bindings.deployments) || !ordered_matches(&saved.tabs, &bindings.tabs)
        || saved.artifact_bindings.as_ref().is_some_and(|original| original != &bindings) {
        return Err("The explicit bindings do not preserve every source entry in order.".into());
    }
    let candidate = ArtifactStateFile {
        format: ARTIFACT_STATE_FORMAT.into(), identity: saved.identity, state: saved.state,
        metadata: ArtifactMetadata { deployments: bindings.deployments, tabs: bindings.tabs, signer: saved.signer },
    };
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
    serde_json::to_writer(temp.as_file_mut(), &candidate).map_err(|error| error.to_string())?;
    temp.as_file().sync_all().map_err(|error| error.to_string())?;
    if before != reconciliation_source_bytes(&dir, legacy)? || checked_profile_dir(workspace, id, false)? != dir {
        return Err("The source checkpoint or profile folder changed; no candidate was written.".into());
    }
    verify_open_file(&dir.join("save.lock"), &lock.0)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_nanos()).unwrap_or(0);
    for copy in 1..=u32::MAX {
        let path = dir.join(format!("state.reconciled-{stamp}-{copy}.json"));
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => temp = error.file,
            Err(error) => return Err(format!("Could not write the reconciled candidate: {}", error.error)),
        }
    }
    Err("Too many reconciled candidates; no file was replaced.".into())
}

/// The saved profiles as JSON for the UI and API. Hosts only, never URLs: a
/// provider key that sits in a fork URL must not reach a consumer.
pub fn list(workspace: &Path) -> Value {
    let config = match crate::config::ChasmConfig::load(workspace) {
        Ok(config) => config,
        Err(_) => return json!([]),
    };
    let active = config.network.active.trim().to_string();
    json!(config.networks.iter().map(|profile| json!({
        "id": profile.id,
        "name": profile.name,
        "host": if profile.is_local() {
            Value::Null
        } else if profile.fork_url.is_empty() {
            json!(format!("env {}", profile.fork_url_env))
        } else {
            json!(host_of(&profile.fork_url))
        },
        "forkBlock": profile.fork_block,
        "chainIdMode": profile.chain_id_mode.as_str(),
        "hardfork": profile.hardfork,
        "optimism": profile.optimism,
        "active": profile.id == active,
        "savedState": has_saved_state(workspace, &profile.id),
    })).collect::<Vec<_>>())
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_string)).unwrap_or_else(|| "remote".into())
}

/// Anvil's hex state dump, which can include block and transaction history.
pub async fn dump_node_state(rpc: &str) -> Result<String, String> {
    let value: String = rpc_call(rpc, "anvil_dumpState", json!([])).await?;
    if valid_dump(&value) { Ok(value) } else { Err("The node returned an empty or invalid state dump.".into()) }
}

/// Restore a full dump. A fork must still be at the checkpoint's original anchor.
pub async fn load_node_state(rpc: &str, state_hex: &str) -> Result<(), String> {
    match rpc_call::<bool>(rpc, "anvil_loadState", json!([state_hex])).await? {
        true => Ok(()),
        false => Err("The node did not accept the saved state.".into()),
    }
}

const MAX_ACCOUNTS_DUMP_BYTES: usize = 16 * 1024 * 1024;

fn accounts_dump_hex(state_hex: &str, limit: usize) -> Result<String, String> {
    use ethers::utils::hex;
    use std::io::Read;

    const INVALID_HEX: &str = "The saved node dump is not valid hex.";
    const TOO_LARGE: &str = "The saved node dump is too large for accounts-only restore.";
    const INVALID_GZIP: &str = "The saved node dump is not valid gzip.";
    let digits = state_hex.strip_prefix("0x").ok_or(INVALID_HEX)?;
    if digits.len() > limit * 2 { return Err(TOO_LARGE.into()); }
    let bytes = hex::decode(digits).map_err(|_| INVALID_HEX)?;
    let json = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = flate2::bufread::GzDecoder::new(bytes.as_slice());
        let mut json = Vec::new();
        decoder.by_ref().take((limit + 1) as u64).read_to_end(&mut json).map_err(|_| INVALID_GZIP)?;
        if json.len() > limit { return Err(TOO_LARGE.into()); }
        if !decoder.into_inner().is_empty() { return Err(INVALID_GZIP.into()); }
        json
    } else {
        bytes
    };

    #[derive(serde::Deserialize, serde::Serialize)]
    struct AccountsOnly<'a> {
        #[serde(borrow)]
        accounts: &'a serde_json::value::RawValue,
    }
    let json = std::str::from_utf8(&json).map_err(|_| "The saved node dump is not UTF-8 JSON.")?;
    if !json.trim_start().starts_with('{') { return Err("The saved node dump must be a JSON object.".into()); }
    let state: AccountsOnly<'_> = serde_json::from_str(json).map_err(|_| "The saved node dump does not contain valid accounts JSON.")?;
    if !state.accounts.get().starts_with('{') { return Err("The saved accounts must be a JSON object.".into()); }
    let raw = serde_json::to_vec(&state).map_err(|_| "Could not encode the saved accounts.")?;
    Ok(format!("0x{}", hex::encode(raw)))
}

/// Overlay saved accounts without importing the old fork's block or transaction history.
/// The dump may include cached upstream accounts, so this can mask newer values.
pub async fn load_node_accounts(rpc: &str, state_hex: &str) -> Result<(), String> {
    let accounts = accounts_dump_hex(state_hex, MAX_ACCOUNTS_DUMP_BYTES)?;
    load_node_state(rpc, &accounts).await.map_err(|_| "The node did not load the saved accounts.".into())
}

/// A snapshot id of the running node, so a restored point is revertable.
pub async fn snapshot(rpc: &str) -> Result<String, String> {
    rpc_call(rpc, "evm_snapshot", json!([])).await
}

async fn rpc_call<T: serde::de::DeserializeOwned>(rpc: &str, method: &str, params: Value) -> Result<T, String> {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(60)).build().map_err(|error| error.to_string())?;
    let mut value: Value = client
        .post(rpc)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .map_err(|error| format!("Could not reach the node: {error}"))?
        .json()
        .await
        .map_err(|error| format!("The node returned invalid JSON: {error}"))?;
    if value.get("error").is_some() { return Err(format!("The node refused {method}.")); }
    let result = value.get_mut("result").map(Value::take).ok_or_else(|| format!("The node returned no result for {method}."))?;
    serde_json::from_value(result).map_err(|_| format!("The node returned an invalid result for {method}."))
}

/// The fork record of the running node, from its own `anvil_nodeInfo`.
pub async fn node_info(rpc: &str) -> Option<Value> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).build().ok()?;
    let body = json!({"jsonrpc":"2.0","id":1,"method":"anvil_nodeInfo","params":[]});
    let response = super::retry::send(|| client.post(rpc).json(&body)).await.ok()?;
    let value = response.json::<Value>().await.ok()?;
    Some(value)
}

/// The fork block actually in use, from the node's own `anvil_nodeInfo`. A
/// `latest` fork pins the block that was head at boot.
pub fn fork_block_of(node_info: Option<&Value>) -> Option<u64> {
    node_info.and_then(|info| info["result"]["forkConfig"]["forkBlockNumber"].as_u64())
}

/// The anchor of the running node: the hash of its fork block, read from the
/// node itself (Anvil serves forked blocks; `anvil_nodeInfo` has no hash). A
/// local chain anchors to its genesis block, which changes on every start.
pub async fn anchor_hash(rpc: &str, fork_block: Option<u64>) -> Option<String> {
    let block = fork_block.map(|block| format!("{block:#x}")).unwrap_or_else(|| "0x0".into());
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build().ok()?;
    let body = json!({"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":[block, false]});
    let value: Value = super::retry::send(|| client.post(rpc).json(&body)).await.ok()?.json().await.ok()?;
    let header = &value["result"];
    let number = header["number"].as_str().and_then(|text| u64::from_str_radix(text.strip_prefix("0x")?, 16).ok());
    if number != Some(fork_block.unwrap_or(0)) { return None; }
    header["hash"].as_str().filter(|hash| valid_hash(hash)).map(str::to_ascii_lowercase)
}

/// The source chain id of a fork RPC, with bounded retries for rate limits.
/// The error text names the host, never a key that may sit in the URL.
pub async fn fetch_source_chain_id(url: &str) -> Result<u64, String> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build().map_err(|error| error.to_string())?;
    let body = json!({"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]});
    let response = super::retry::send(|| client.post(url).json(&body)).await.map_err(|_| format!("no answer from {}", host_of(url)))?;
    if response.status().as_u16() == 429 {
        return Err("still rate limited (HTTP 429) after retries; use a provider URL with a key".into());
    }
    let value: Value = response.json().await.map_err(|_| "the answer was not JSON-RPC".to_string())?;
    let text = value["result"].as_str().unwrap_or_default();
    text.strip_prefix("0x").and_then(|digits| u64::from_str_radix(digits, 16).ok())
        .ok_or_else(|| "the answer did not contain a hexadecimal chain id".into())
}

/// The switch marker: written before a network switch reopens the project,
/// so boot can fall back to the previous profile if the target never becomes
/// ready. Removed after any boot that gets a node ready.
#[derive(serde::Serialize, serde::Deserialize)]
struct SwitchRecord {
    from: String,
    to: String,
}

fn switch_path(root: &Path) -> PathBuf {
    root.join(".chasm").join("network-switch.json")
}

pub fn write_switch(root: &Path, from: &str, to: &str) {
    let (Ok(from_name), Ok(to_name)) = (profile_name(from), profile_name(to)) else { return };
    if from_name == to_name {
        return;
    }
    let record = SwitchRecord { from: from.to_string(), to: to.to_string() };
    if let Ok(text) = serde_json::to_string(&record) {
        let _ = std::fs::create_dir_all(root.join(".chasm"));
        let _ = std::fs::write(switch_path(root), text);
    }
}

pub fn read_switch(root: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(switch_path(root)).ok()?;
    let record: SwitchRecord = serde_json::from_str(&text).ok()?;
    (record.from != record.to).then_some((record.from, record.to))
}

pub fn clear_switch(root: &Path) {
    let _ = std::fs::remove_file(switch_path(root));
}

/// The profile that a failed switch falls back to, if one is recorded and it
/// still resolves. The marker is cleared either way: it describes one attempt.
pub fn fallback_settings(root: &Path, failed_profile: &str) -> Option<NetworkSettings> {
    let record = read_switch(root);
    clear_switch(root);
    let (from, to) = record?;
    let (from, to) = (profile_name(&from).ok()?, profile_name(&to).ok()?);
    if to != profile_name(failed_profile).ok()? || from == to { return None; }
    let config = crate::config::ChasmConfig::load(root).ok()?;
    if profile_name(config.network.active.trim()).ok()? != to { return None; }
    if from == crate::config::NetworkProfile::LOCAL_ID {
        return Some(NetworkSettings::local());
    }
    config.profile(from).and_then(|profile| profile.resolve_url().ok().map(|url| NetworkSettings {
        profile_id: profile.id.clone(),
        fork_url: url,
        fork_block: profile.fork_block,
        chain_id_mode: profile.chain_id_mode,
        hardfork: profile.hardfork.clone(),
        optimism: profile.optimism,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_keys_are_stable_per_profile_chain_and_block() {
        let mainnet = NetworkIdentity { profile_id: "mainnet".into(), source_chain_id: Some(1), fork_block: Some(21_000_000), anchor_hash: Some("0xabc".into()), execution_chain_id: 31337 };
        assert_eq!(mainnet.key(), "mainnet:1:21000000");
        let local = NetworkIdentity { profile_id: String::new(), source_chain_id: None, fork_block: None, anchor_hash: None, execution_chain_id: 31337 };
        assert_eq!(local.key(), "local:0:0");
        assert_ne!(mainnet.key(), NetworkIdentity { fork_block: Some(21_000_001), ..mainnet.clone() }.key());
        // Serde round trip keeps every field; key() ignores the anchor.
        let json = serde_json::to_string(&mainnet).unwrap();
        let back: NetworkIdentity = serde_json::from_str(&json).unwrap();
        assert_eq!(back, mainnet);
        assert!(!json.contains("anchor_hash") || json.contains("0xabc"));
    }

    #[test]
    fn fork_block_comes_from_real_node_info() {
        // The shape Anvil 1.x returns: forkConfig has the number, no hash.
        let info = serde_json::json!({"result":{"currentBlockNumber":"0x193cf29","forkConfig":{"forkUrl":"https://rpc.example","forkBlockNumber":26464041,"forkRetryBackoff":1000}}});
        assert_eq!(fork_block_of(Some(&info)), Some(26_464_041));
        assert_eq!(fork_block_of(Some(&serde_json::json!({"result":{"forkConfig":{}}}))), None, "a local chain has no fork block");
        assert_eq!(fork_block_of(None), None);
    }

    #[test]
    fn switch_markers_round_trip_and_clear() {
        let root = tempfile::tempdir().unwrap();
        assert!(read_switch(root.path()).is_none());
        write_switch(root.path(), "local", "local");
        assert!(read_switch(root.path()).is_none(), "same-profile switches write nothing");
        write_switch(root.path(), "", "local");
        assert!(read_switch(root.path()).is_none(), "both spellings refer to the built-in local chain");
        write_switch(root.path(), "local", "mainnet");
        assert_eq!(read_switch(root.path()), Some(("local".to_string(), "mainnet".to_string())));
        clear_switch(root.path());
        assert!(read_switch(root.path()).is_none());
        clear_switch(root.path());
    }

    #[test]
    fn fallback_only_applies_to_a_failed_switch_away() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".chasm")).unwrap();
        std::fs::write(
            root.path().join(".chasm/chasm.toml"),
            "[[networks]]\nid = \"mainnet\"\nfork_url = \"https://rpc.example\"\n[network]\nactive = \"mainnet\"\n",
        ).unwrap();
        // The marker describes local -> mainnet; mainnet failed. The previous
        // network is the built-in local chain, which is not in [[networks]].
        write_switch(root.path(), "local", "mainnet");
        let fallback = fallback_settings(root.path(), "mainnet").unwrap();
        assert!(fallback.is_local());
        // No marker, or a fallback that names the failed profile: none.
        assert!(fallback_settings(root.path(), "sepolia").is_none());
        write_switch(root.path(), "mainnet", "mainnet");
        assert!(fallback_settings(root.path(), "mainnet").is_none(), "same-profile markers never fall back");
        write_switch(root.path(), "local", "sepolia");
        assert!(fallback_settings(root.path(), "mainnet").is_none(), "a stale marker targets another profile");
        assert!(read_switch(root.path()).is_none());
        std::fs::write(root.path().join(".chasm/chasm.toml"), "[[networks]]\nid = \"mainnet\"\nfork_url = \"https://rpc.example\"\n").unwrap();
        write_switch(root.path(), "mainnet", "local");
        assert_eq!(fallback_settings(root.path(), "").unwrap().profile_id, "mainnet");
    }

    fn identity(profile: &str, chain: Option<u64>, block: Option<u64>) -> NetworkIdentity {
        NetworkIdentity { profile_id: profile.into(), source_chain_id: chain, fork_block: block, anchor_hash: block.map(|_| format!("0x{}", "ab".repeat(32))), execution_chain_id: 31337 }
    }

    #[test]
    fn profile_lock_serializes_writers_and_releases_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let dir = checked_profile_dir(root.path(), "", true).unwrap();
        let first = lock_profile(&dir).unwrap();
        assert!(lock_profile(&dir).unwrap_err().contains("Another Chasm instance"));
        assert!(lock_profile_read(&dir).is_err(), "readers cannot overlap a writer");
        drop(first);
        let reader = lock_profile_read(&dir).unwrap();
        let second_reader = lock_profile_read(&dir).unwrap();
        assert!(lock_profile(&dir).is_err(), "writers cannot overlap shared readers");
        drop(second_reader);
        drop(reader);
        assert!(lock_profile(&dir).is_ok(), "the OS releases the lock with the handle");
    }

    #[test]
    fn existing_read_only_lock_allows_a_shared_checkpoint_reader() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        save_profile_state(root.path(), "fork", &who, "0xab".into(), vec![], vec![], None).unwrap();
        let lock = profile_dir(root.path(), "fork").unwrap().join("save.lock");
        let mut permissions = std::fs::metadata(&lock).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&lock, permissions).unwrap();
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Restored { .. }));
        let mut permissions = std::fs::metadata(&lock).unwrap().permissions();
        permissions.set_readonly(false);
        std::fs::set_permissions(&lock, permissions).unwrap();
    }

    #[test]
    fn missing_lock_bootstraps_when_writable_but_never_hides_an_orphan() {
        let root = tempfile::tempdir().unwrap();
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let who = identity("fork", Some(1), Some(5));
        assert!(!dir.join("save.lock").exists());
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::None));
        assert!(dir.join("save.lock").is_file());
        assert!(!has_saved_state(root.path(), "fork"));
        std::fs::write(dir.join(".tmp-orphan"), b"unidentified").unwrap();
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
        assert_eq!(std::fs::read(dir.join(".tmp-orphan")).unwrap(), b"unidentified");
    }

    #[test]
    fn read_only_regular_open_supports_bounded_reads() {
        use std::io::{Read, Write};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fixture");
        std::fs::write(&path, b"abcdef").unwrap();
        let mut opened = regular_open(&path).unwrap();
        let mut prefix = Vec::new();
        Read::by_ref(&mut opened).take(3).read_to_end(&mut prefix).unwrap();
        assert_eq!(prefix, b"abc");
        assert!(opened.write_all(b"changed").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"abcdef");
    }

    #[tokio::test]
    async fn held_profile_writes_a_candidate_without_touching_its_checkpoint() {
        use super::super::session::DesktopState;
        use std::sync::{Arc, Mutex};
        let root = tempfile::tempdir().unwrap();
        let who = identity("", None, None);
        save_profile_state(root.path(), "", &who, "0x1234".into(), vec![("Old".into(), "0x42".into())], vec![], None).unwrap();
        let path = profile_dir(root.path(), "").unwrap().join("state.json");
        let before = std::fs::read(&path).unwrap();
        let mut state = DesktopState::new(root.path().to_owned(), 1.0);
        state.network_identity = Some(who);
        state.profile_state_held = true;
        state.deployments.push(super::super::session::Deployment { name: "Current".into(), address: "0x99".into() });
        assert_eq!(state.current_network_deployments(), vec![("Current".into(), "0x99".into())]);
        let shared = Arc::new(Mutex::new(state));
        let candidate = save_held_candidate_with_dump(&shared, |_| async { Ok("0xabcd".into()) }).await.unwrap();
        assert!(candidate.file_name().is_some_and(|name| name.to_string_lossy().starts_with("state.candidate-")));
        assert_eq!(std::fs::read(&path).unwrap(), before, "the held checkpoint keeps its bytes");
        let saved: Value = serde_json::from_slice(&std::fs::read(&candidate).unwrap()).unwrap();
        assert_eq!(saved["format"], CANDIDATE_FORMAT);
        assert_eq!(saved["state"], "0xabcd");
        assert_eq!(saved["metadata"]["deployments"][0][0], "Current");
        assert_eq!(saved["artifact_bindings"]["deployments"][0]["artifact_id"], Value::Null);
        assert!(has_saved_state(root.path(), ""));
        assert!(matches!(load_profile_state(root.path(), "", &identity("", None, None), false), LoadOutcome::Deferred { .. }), "a candidate must not be silently ignored on reopen");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let candidate_bytes = std::fs::read(&candidate).unwrap();
        assert!(save_profile_state(root.path(), "", &identity("", None, None), "0xbeef".into(), vec![], vec![], None).is_err());
        assert_eq!(std::fs::read(&candidate).unwrap(), candidate_bytes, "the candidate survives a refused save");
    }

    #[test]
    fn tags_name_their_network_and_files() {
        let mainnet = identity("mainnet", Some(1), Some(21_000_000)).tag();
        assert_eq!(mainnet.slug(), "mainnet-21000000");
        assert!(mainnet.describe().contains("Ethereum (1)"));
        let local = identity("", None, None).tag();
        assert_eq!(local.slug(), "local");
        assert_eq!(local.describe(), "the local chain");
        // Untagged data (None at the call site) is old, never foreign; an
        // explicit local tag IS foreign to a fork.
        let untagged: Option<NetworkTag> = None;
        assert!(!untagged.map(|tag| tag.is_foreign(Some(&identity("mainnet", Some(1), None)))).unwrap_or(false));
        assert!(Some(local.clone()).is_some_and(|tag| tag.is_foreign(Some(&identity("mainnet", Some(1), None)))));
        assert!(mainnet.is_foreign(Some(&identity("", None, None))), "a mainnet tag is foreign to the local chain");
        assert!(!mainnet.is_foreign(Some(&identity("mainnet", Some(1), Some(21_000_001)))), "only the chain is compared, not the block");
        assert!(mainnet.is_foreign(Some(&identity("sepolia", Some(11155111), None))));
        // Serde round trip keeps every field.
        let back: NetworkTag = serde_json::from_str(&serde_json::to_string(&mainnet).unwrap()).unwrap();
        assert_eq!(back, mainnet);
    }

    #[test]
    fn profile_state_saves_loads_archives_and_defers() {
        let root = tempfile::tempdir().unwrap();
        let networks = root.path().join(".chasm/networks");
        assert!(!has_saved_state(root.path(), "mainnet"));
        let saved = identity("mainnet", Some(1), Some(21_000_000));
        let write = |id: &str, who: &NetworkIdentity| save_profile_state(root.path(), id, who, "0xdeadbeef".into(), vec![("Bank".into(), "0x00aa".into())], vec![("Bank".into(), "0x00aa".into())], Some(SignerChoice::DevAccount { index: 0 })).unwrap();
        write("mainnet", &saved);
        assert!(has_saved_state(root.path(), "mainnet"));
        // Same chain, same block: restored.
        match load_profile_state(root.path(), "mainnet", &saved, true) {
            LoadOutcome::Restored { saved, moved_blocks } => {
                assert!(!moved_blocks);
                assert_eq!(saved.state, "0xdeadbeef");
                assert_eq!(saved.deployments, vec![("Bank".into(), "0x00aa".into())]);
                assert_eq!(saved.signer, Some(SignerChoice::DevAccount { index: 0 }));
            }
            other => panic!("{other:?}"),
        }
        // Same chain, later fork block (a moved `latest`): restored, noted.
        let later = NetworkIdentity { anchor_hash: Some(format!("0x{}", "cd".repeat(32))), ..identity("mainnet", Some(1), Some(21_000_500)) };
        assert!(matches!(load_profile_state(root.path(), "mainnet", &later, true), LoadOutcome::Restored { moved_blocks: true, .. }));
        // Source chain unknown (a 429 at boot): deferred, files untouched.
        let unknown = identity("mainnet", None, Some(21_000_000));
        assert!(matches!(load_profile_state(root.path(), "mainnet", &unknown, true), LoadOutcome::Deferred { .. }));
        assert!(has_saved_state(root.path(), "mainnet"), "a deferred state stays where it is");
        assert!(!identity_complete(&unknown, true));
        let path = networks.join("mainnet/state.json");
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(load_profile_state(root.path(), "mainnet", &identity("mainnet", Some(11155111), Some(10)), true), LoadOutcome::Deferred { .. }));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(has_saved_state(root.path(), "mainnet"));
        assert!(!std::fs::read_dir(&networks).unwrap().flatten().any(|entry| entry.file_name().to_string_lossy().starts_with("mainnet.rejected-")));
        // Same block, different anchor hash: held in place.
        write("forky", &identity("forky", Some(1), Some(5)));
        let reorganized = NetworkIdentity { anchor_hash: Some(format!("0x{}", "ee".repeat(32))), ..identity("forky", Some(1), Some(5)) };
        assert!(matches!(load_profile_state(root.path(), "forky", &reorganized, true), LoadOutcome::Deferred { .. }));
        // A local chain's genesis changes every start: anchors are not compared.
        write("", &NetworkIdentity { anchor_hash: Some(format!("0x{}", "aa".repeat(32))), ..identity("", None, None) });
        assert!(has_saved_state(root.path(), "local"));
        let restarted = NetworkIdentity { anchor_hash: Some(format!("0x{}", "bb".repeat(32))), ..identity("", None, None) };
        assert!(matches!(load_profile_state(root.path(), "", &restarted, false), LoadOutcome::Restored { .. }));
        // No saved files at all: None. Archiving nothing is an error.
        assert!(matches!(load_profile_state(root.path(), "ghost", &saved, true), LoadOutcome::None));
        assert!(archive_profile_state(root.path(), "ghost", "discarded").is_err());
        // A discarded clean fork is moved aside too.
        write("sepolia", &identity("sepolia", Some(11155111), Some(10)));
        let name = archive_profile_state(root.path(), "sepolia", "discarded").unwrap();
        assert!(name.starts_with("sepolia.discarded-") && !has_saved_state(root.path(), "sepolia"));
    }

    #[test]
    fn network_mismatch_and_incomplete_identity_preserve_the_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let old = identity("fork", Some(1), Some(42));
        save_profile_state(root.path(), "fork", &old, "0x1234".into(), vec![], vec![], None).unwrap();
        let dir = profile_dir(root.path(), "fork").unwrap();
        let bytes = std::fs::read(dir.join("state.json")).unwrap();
        let foreign = identity("fork", Some(2), Some(42));
        let mismatch = load_profile_state(root.path(), "fork", &foreign, true);
        assert!(matches!(mismatch, LoadOutcome::Deferred { reason } if reason.contains("held")));
        assert!(has_saved_state(root.path(), "fork"), "a mismatched checkpoint stays in place");
        for incomplete in [NetworkIdentity { source_chain_id: None, ..old.clone() }, NetworkIdentity { fork_block: None, ..old.clone() },
            NetworkIdentity { anchor_hash: None, ..old.clone() }, NetworkIdentity { anchor_hash: Some(format!("0x{}g", "0".repeat(63))), ..old.clone() }] {
            assert!(!identity_complete(&incomplete, true));
            assert!(matches!(load_profile_state(root.path(), "fork", &incomplete, true), LoadOutcome::Deferred { .. }));
        }
        assert!(matches!(load_profile_state(root.path(), "fork", &NetworkIdentity { execution_chain_id: old.execution_chain_id + 1, ..old.clone() }, true), LoadOutcome::Deferred { .. }));
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), bytes);
    }

    #[test]
    fn legacy_metadata_must_match_and_is_never_mixed_into_a_new_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let now = identity("fork", Some(1), Some(5));
        let old = NetworkIdentity { anchor_hash: None, ..now.clone() };
        let write = |name: &str, data: Value| std::fs::write(dir.join(name), data.to_string()).unwrap();
        write("state.json", json!({"format":LEGACY_FORMAT,"identity":old,"state":"0xab"}));
        write("deployments.json", json!({"format":LEGACY_FORMAT,"identity":old,"deployments":[["Legacy","0x42"]],"tabs":[]}));
        write("signer.json", json!({"format":LEGACY_FORMAT,"identity":now}));
        assert!(matches!(load_profile_state(root.path(), "fork", &now, true), LoadOutcome::Deferred { .. }));
        write("signer.json", json!({"format":LEGACY_FORMAT,"identity":old}));
        let original = std::fs::read(dir.join("state.json")).unwrap();
        assert!(matches!(load_profile_state(root.path(), "fork", &now, true), LoadOutcome::Deferred { .. }));
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), original);
        write("state.json", json!({"format":LEGACY_FORMAT,"identity":now,"state":"0xab"}));
        write("deployments.json", json!({"format":LEGACY_FORMAT,"identity":now,"deployments":[["Legacy","0x42"]],"tabs":[]}));
        write("signer.json", json!({"format":LEGACY_FORMAT,"identity":now}));
        assert!(matches!(load_profile_state(root.path(), "fork", &now, true), LoadOutcome::Restored { saved, .. } if saved.deployments.len() == 1));
        let original = std::fs::read(dir.join("state.json")).unwrap();
        assert!(save_profile_state(root.path(), "fork", &now, "0xcd".into(), vec![], vec![], None).is_err());
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), original);
    }

    #[test]
    fn ambiguous_legacy_metadata_is_held_without_migration() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let state = json!({"format":LEGACY_FORMAT,"identity":who,"state":"0xab"}).to_string();
        let deployments = json!({"format":LEGACY_FORMAT,"identity":who,"deployments":[],"tabs":[]}).to_string();
        let signer = json!({"format":LEGACY_FORMAT,"identity":who}).to_string();
        std::fs::write(dir.join("state.json"), &state).unwrap();
        std::fs::write(dir.join("deployments.json"), &deployments).unwrap();
        std::fs::write(dir.join("signer.json"), &signer).unwrap();
        for bytes in [
            deployments.replace("\"tabs\":[]", "\"tabs\":[],\"tabs\":[]"),
            deployments.replace("\"tabs\":[]", "\"tabs\":[],\"unknown\":true"),
        ] {
            assert_ne!(bytes, deployments);
            std::fs::write(dir.join("deployments.json"), &bytes).unwrap();
            assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
            assert!(matches!(checkpoint_reconciliation_status(root.path(), "fork"), ReconciliationStatus::Held { .. }));
            assert_eq!(std::fs::read(dir.join("deployments.json")).unwrap(), bytes.as_bytes());
            assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), state.as_bytes());
        }
    }

    #[test]
    fn modern_checkpoint_reopens_with_its_lock_but_not_unowned_sidecars() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        save_profile_state(root.path(), "fork", &who, "0xab".into(), vec![], vec![], None).unwrap();
        let dir = profile_dir(root.path(), "fork").unwrap();
        assert!(dir.join("save.lock").is_file());
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Restored { .. }));
        save_profile_state(root.path(), "fork", &who, "0xcd".into(), vec![], vec![], None).unwrap();
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Restored { saved, .. } if saved.state == "0xcd"));
        let checkpoint = std::fs::read(dir.join("state.json")).unwrap();
        for name in ["deployments.json", "state.candidate-1-1.json", "other.json"] {
            let path = dir.join(name);
            std::fs::write(&path, b"legacy bytes").unwrap();
            assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
            assert!(save_profile_state(root.path(), "fork", &who, "0xef".into(), vec![], vec![], None).is_err());
            assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), checkpoint);
            assert_eq!(std::fs::read(&path).unwrap(), b"legacy bytes");
            std::fs::remove_file(path).unwrap();
        }
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Restored { .. }));
    }

    #[test]
    fn explicit_fork_flag_does_not_depend_on_profile_name() {
        let root = tempfile::tempdir().unwrap();
        let named_local = identity("named-local", None, None);
        assert!(prepare_profile_state(root.path(), "named-local", &named_local, true, "0xab".into(), vec![], vec![], None).is_err());
        save_profile_state(root.path(), "named-local", &named_local, "0xab".into(), vec![], vec![], None).unwrap();
        assert!(matches!(load_profile_state(root.path(), "named-local", &named_local, false), LoadOutcome::Restored { .. }));
        let unnamed_unknown_fork = identity("", None, None);
        assert!(prepare_profile_state(root.path(), "", &unnamed_unknown_fork, true, "0xab".into(), vec![], vec![], None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_ids_come_from_distinct_nofollow_handles() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();
        let open = regular_open(&first).unwrap();
        let same = regular_open(&first).unwrap();
        let other = regular_open(&second).unwrap();
        assert_eq!(windows_file_id(&open).unwrap(), windows_file_id(&same).unwrap());
        assert_ne!(windows_file_id(&open).unwrap(), windows_file_id(&other).unwrap());
    }

    #[test]
    fn duplicated_json_keys_cannot_overwrite_a_modern_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let valid = json!({"format":STATE_FORMAT,"identity":who,"state":"0xab","metadata":{"deployments":[],"tabs":[],"signer":null}}).to_string();
        for (old, duplicate) in [
            ("\"state\":\"0xab\"", "\"state\":\"0xab\",\"state\":\"0xcd\""),
            ("\"profile_id\":\"fork\"", "\"profile_id\":\"fork\",\"profile_id\":\"fork\""),
            ("\"deployments\":[]", "\"deployments\":[],\"deployments\":[]"),
            ("\"signer\":null", "\"signer\":null,\"signer\":null"),
            ("\"state\":\"0xab\"", "\"extra\":1,\"extra\":2,\"state\":\"0xab\""),
        ] {
            let injected = valid.replace(old, duplicate);
            assert_ne!(injected, valid);
            let bytes = injected.into_bytes();
            std::fs::write(dir.join("state.json"), &bytes).unwrap();
            assert!(parse_modern_checkpoint(&bytes).is_err());
            assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
            assert!(save_profile_state(root.path(), "fork", &who, "0xef".into(), vec![], vec![], None).is_err());
            assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), bytes);
        }
    }

    #[test]
    fn orphan_candidate_and_unknown_checkpoint_fields_are_preserved() {
        let root = tempfile::tempdir().unwrap();
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let who = identity("fork", Some(1), Some(5));
        std::fs::write(dir.join("state.candidate-1-1.json"), b"candidate").unwrap();
        assert!(has_saved_state(root.path(), "fork"));
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
        assert!(save_profile_state(root.path(), "fork", &who, "0xab".into(), vec![], vec![], None).is_err());
        assert!(!dir.join("state.json").exists());
        std::fs::remove_file(dir.join("state.candidate-1-1.json")).unwrap();
        let mut modern = json!({"format":STATE_FORMAT,"identity":who,"state":"0xab","metadata":{"deployments":[],"tabs":[],"signer":null}});
        modern["metadata"]["unknown"] = json!([1]);
        let bytes = modern.to_string().into_bytes();
        std::fs::write(dir.join("state.json"), &bytes).unwrap();
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
        assert!(save_profile_state(root.path(), "fork", &who, "0xcd".into(), vec![], vec![], None).is_err());
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), bytes);
    }

    #[test]
    fn artifact_checkpoint_round_trips_ids_without_changing_legacy_sources() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let address = format!("0x{}", "12".repeat(20));
        let id = super::super::contract_state::ArtifactId("ab".repeat(32));
        let binding = ArtifactBinding { name: "Bank".into(), address: address.clone(), artifact_id: Some(id.clone()), tab_id: None, tab_source: None };
        let tab = ArtifactBinding { tab_id: Some("document-bank".into()), tab_source: Some(TabSource::Deployment), ..binding.clone() };
        let bindings = SavedArtifactBindings { deployments: vec![binding], tabs: vec![tab] };
        let (temp, target) = prepare_artifact_profile_state(root.path(), "fork", &who, true, "0xab".into(), bindings.clone(), None).unwrap();
        let expected = checkpoint_revision(&target).unwrap();
        publish_profile_state(temp, target.clone(), &who, expected).unwrap();
        let original = std::fs::read(&target).unwrap();
        let LoadOutcome::Restored { saved, .. } = load_profile_state(root.path(), "fork", &who, true) else { panic!("v3 checkpoint was not restored") };
        assert_eq!(saved.artifact_bindings, Some(bindings.clone()));
        assert_eq!(saved.deployments, vec![("Bank".into(), address)]);
        assert!(!saved.legacy_format);
        let (temp, target) = prepare_artifact_profile_state(root.path(), "fork", &who, true, "0xcd".into(), bindings.clone(), None).unwrap();
        let expected = checkpoint_revision(&target).unwrap();
        publish_profile_state(temp, target.clone(), &who, expected).unwrap();
        assert_ne!(std::fs::read(&target).unwrap(), original);

        let mut v2 = serde_json::to_value(SavedStateFile {
            format: STATE_FORMAT.into(), identity: who.clone(), state: "0xab".into(),
            metadata: Some(CheckpointMetadata { deployments: vec![], tabs: vec![], signer: None }),
        }).unwrap();
        v2["metadata"]["unknown"] = json!(true);
        for source in [v2.to_string(), v2.to_string().replace("\"state\":\"0xab\"", "\"state\":\"0xab\",\"state\":\"0xcd\"")] {
            std::fs::write(&target, source.as_bytes()).unwrap();
            let (temp, destination) = prepare_artifact_profile_state(root.path(), "fork", &who, true, "0xef".into(), bindings.clone(), None).unwrap();
            assert!(publish_profile_state(temp, destination.clone(), &who, checkpoint_revision(&destination).unwrap()).is_err());
            assert_eq!(std::fs::read(&target).unwrap(), source.as_bytes());
        }
        let v2 = SavedStateFile {
            format: STATE_FORMAT.into(), identity: who.clone(), state: "0xab".into(),
            metadata: Some(CheckpointMetadata { deployments: vec![], tabs: vec![], signer: None }),
        };
        std::fs::write(&target, serde_json::to_vec(&v2).unwrap()).unwrap();
        let bytes = std::fs::read(&target).unwrap();
        let (temp, destination) = prepare_artifact_profile_state(root.path(), "fork", &who, true, "0xef".into(), bindings, None).unwrap();
        assert!(publish_profile_state(temp, destination.clone(), &who, checkpoint_revision(&destination).unwrap()).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
    }

    #[test]
    fn artifact_checkpoint_rejects_ambiguous_metadata_without_touching_bytes() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let address = format!("0x{}", "12".repeat(20));
        let id = super::super::contract_state::ArtifactId("ab".repeat(32));
        let binding = ArtifactBinding { name: "Bank".into(), address, artifact_id: Some(id), tab_id: None, tab_source: None };
        let base = serde_json::to_string(&ArtifactStateFile {
            format: ARTIFACT_STATE_FORMAT.into(), identity: who.clone(), state: "0xab".into(),
            metadata: ArtifactMetadata { deployments: vec![binding.clone()], tabs: vec![], signer: None },
        }).unwrap();
        let mut unknown: Value = serde_json::from_str(&base).unwrap();
        unknown["metadata"]["extra"] = json!(true);
        let mut missing: Value = serde_json::from_str(&base).unwrap();
        missing["metadata"]["deployments"][0]["artifact_id"] = Value::Null;
        let mut duplicated: Value = serde_json::from_str(&base).unwrap();
        duplicated["metadata"]["deployments"] = json!([binding.clone(), binding]);
        for bytes in [unknown.to_string(), missing.to_string(), duplicated.to_string(), base.replace("\"state\":\"0xab\"", "\"state\":\"0xab\",\"state\":\"0xcd\"")] {
            assert!(parse_artifact_checkpoint(bytes.as_bytes()).is_err());
            let path = dir.join("state.json");
            std::fs::write(&path, bytes.as_bytes()).unwrap();
            assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
            assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
        }
    }

    #[test]
    fn explicit_reconciliation_preserves_legacy_source_and_unowned_files() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let address = format!("0x{}", "12".repeat(20));
        let original = json!({"format":LEGACY_FORMAT,"identity":who,"state":"0xab"}).to_string();
        let deployments = json!({"format":LEGACY_FORMAT,"identity":who,"deployments":[["Bank",address]],"tabs":[["Bank",address],["Bank",address]]}).to_string();
        let signer = json!({"format":LEGACY_FORMAT,"identity":who,"signer":{"kind":"dev_account","index":0}}).to_string();
        std::fs::write(dir.join("state.json"), &original).unwrap();
        std::fs::write(dir.join("deployments.json"), &deployments).unwrap();
        std::fs::write(dir.join("signer.json"), &signer).unwrap();
        std::fs::write(dir.join("unowned.json"), b"leave me alone").unwrap();
        let ReconciliationStatus::Ready { revision, format: LEGACY_FORMAT, tabs: 2, .. } = checkpoint_reconciliation_status(root.path(), "fork") else { panic!("legacy source is not ready") };
        let id = super::super::contract_state::ArtifactId("ab".repeat(32));
        let deployment = ArtifactBinding { name: "Bank".into(), address: address.clone(), artifact_id: Some(id.clone()), tab_id: None, tab_source: None };
        let tab = |name: &str| ArtifactBinding { tab_id: Some(name.into()), tab_source: Some(TabSource::Deployment), ..deployment.clone() };
        let bindings = SavedArtifactBindings { deployments: vec![deployment.clone()], tabs: vec![tab("document-first"), tab("document-second")] };
        let candidate = reconcile_checkpoint(root.path(), "fork", revision, bindings.clone()).unwrap();
        assert!(candidate.file_name().unwrap().to_string_lossy().starts_with("state.reconciled-"));
        let parsed = parse_artifact_checkpoint(&std::fs::read(candidate).unwrap()).unwrap();
        assert_eq!(parsed.metadata.signer, Some(SignerChoice::DevAccount { index: 0 }));
        assert_eq!(parsed.metadata.tabs, bindings.tabs);
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), original.as_bytes());
        assert_eq!(std::fs::read(dir.join("deployments.json")).unwrap(), deployments.as_bytes());
        assert_eq!(std::fs::read(dir.join("signer.json")).unwrap(), signer.as_bytes());
        assert_eq!(std::fs::read(dir.join("unowned.json")).unwrap(), b"leave me alone");
        assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
        assert!(matches!(checkpoint_reconciliation_status(root.path(), "fork"), ReconciliationStatus::Ready { .. }));
        let changed = signer.replace("\"index\":0", "\"index\":1");
        assert_ne!(signer, changed);
        std::fs::write(dir.join("signer.json"), &changed).unwrap();
        assert!(reconcile_checkpoint(root.path(), "fork", revision, bindings).is_err());
        assert_eq!(std::fs::read(dir.join("signer.json")).unwrap(), changed.as_bytes());
    }

    #[test]
    fn v2_and_v3_reconciliation_never_promote_or_guess_tab_identity() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let address = format!("0x{}", "12".repeat(20));
        save_profile_state(root.path(), "fork", &who, "0xab".into(), vec![], vec![("Bank".into(), address.clone()), ("Bank".into(), address.clone())], None).unwrap();
        let dir = profile_dir(root.path(), "fork").unwrap();
        let original = std::fs::read(dir.join("state.json")).unwrap();
        assert!(matches!(checkpoint_reconciliation_status(root.path(), "fork"), ReconciliationStatus::Ready { format: STATE_FORMAT, tabs: 2, .. }));
        let attachment = |tab_id: &str| ArtifactBinding {
            name: "Bank".into(), address: address.clone(), artifact_id: Some(super::super::contract_state::ArtifactId("ab".repeat(32))),
            tab_id: Some(tab_id.into()), tab_source: Some(TabSource::Attachment),
        };
        let bindings = SavedArtifactBindings { deployments: vec![], tabs: vec![attachment("document-one"), attachment("document-two")] };
        let revision = CheckpointRevision::from_bytes(&original);
        let first = reconcile_checkpoint(root.path(), "fork", revision, bindings.clone()).unwrap();
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), original);
        let parsed = parse_artifact_checkpoint(&std::fs::read(&first).unwrap()).unwrap();
        assert_eq!(parsed.metadata.tabs, bindings.tabs);
        let second = reconcile_checkpoint(root.path(), "fork", revision, bindings.clone()).unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap());
        let mut ambiguous = bindings.clone();
        ambiguous.tabs[1].tab_id = ambiguous.tabs[0].tab_id.clone();
        assert!(reconcile_checkpoint(root.path(), "fork", revision, ambiguous).is_err());
        std::fs::write(dir.join("state.json"), std::fs::read(&first).unwrap()).unwrap();
        let v3 = std::fs::read(dir.join("state.json")).unwrap();
        let revision = CheckpointRevision::from_bytes(&v3);
        assert!(matches!(checkpoint_reconciliation_status(root.path(), "fork"), ReconciliationStatus::Ready { format: ARTIFACT_STATE_FORMAT, tabs: 2, .. }));
        let mut changed = bindings.clone();
        changed.tabs[0].tab_id = Some("document-other".into());
        assert!(reconcile_checkpoint(root.path(), "fork", revision, changed).is_err());
        reconcile_checkpoint(root.path(), "fork", revision, bindings).unwrap();
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), v3);
    }

    #[test]
    fn explicit_reconciliation_rejects_stale_or_inexact_bindings() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("fork", Some(1), Some(5));
        let address = format!("0x{}", "12".repeat(20));
        save_profile_state(root.path(), "fork", &who, "0xab".into(), vec![("Bank".into(), address.clone())], vec![("Bank".into(), address.clone())], None).unwrap();
        let dir = profile_dir(root.path(), "fork").unwrap();
        let original = std::fs::read(dir.join("state.json")).unwrap();
        let revision = CheckpointRevision::from_bytes(&original);
        let binding = ArtifactBinding { name: "Bank".into(), address, artifact_id: Some(super::super::contract_state::ArtifactId("ab".repeat(32))), tab_id: None, tab_source: None };
        let bindings = SavedArtifactBindings {
            deployments: vec![binding.clone()],
            tabs: vec![ArtifactBinding { tab_id: Some("document-bank".into()), tab_source: Some(TabSource::Attachment), ..binding }],
        };
        assert!(reconcile_checkpoint(root.path(), "fork", CheckpointRevision::Missing, bindings.clone()).is_err());
        let mut missing = bindings.clone();
        missing.tabs.clear();
        assert!(reconcile_checkpoint(root.path(), "fork", revision, missing).is_err());
        let mut unknown: Value = serde_json::from_slice(&original).unwrap();
        unknown["metadata"]["unrecognized"] = json!(true);
        let unknown = unknown.to_string();
        std::fs::write(dir.join("state.json"), &unknown).unwrap();
        assert!(reconcile_checkpoint(root.path(), "fork", revision, bindings.clone()).is_err());
        assert!(matches!(checkpoint_reconciliation_status(root.path(), "fork"), ReconciliationStatus::Held { .. }));
        assert!(reconcile_checkpoint(root.path(), "fork", CheckpointRevision::from_bytes(unknown.as_bytes()), bindings).is_err());
        assert_eq!(std::fs::read(dir.join("state.json")).unwrap(), unknown.as_bytes());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[test]
    fn different_fork_provenance_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let previous = identity("fork", Some(1), Some(5));
        save_profile_state(root.path(), "fork", &previous, "0xab".into(), vec![], vec![], None).unwrap();
        let path = profile_dir(root.path(), "fork").unwrap().join("state.json");
        let bytes = std::fs::read(&path).unwrap();
        for next in [identity("fork", Some(2), Some(5)), identity("fork", Some(1), Some(6)),
            NetworkIdentity { anchor_hash: Some(format!("0x{}", "cd".repeat(32))), ..previous.clone() }] {
            assert!(save_profile_state(root.path(), "fork", &next, "0xcd".into(), vec![], vec![], None).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_lock_is_not_opened_or_followed() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("outside");
        std::fs::write(&sentinel, b"untouched").unwrap();
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        let link = dir.join("save.lock");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sentinel, &link).unwrap();
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(&sentinel, &link) {
            if error.raw_os_error() == Some(1314) { return; }
            panic!("{error}");
        }
        assert!(regular_open(&link).is_err());
        assert!(lock_profile(&dir).is_err());
        assert!(save_profile_state(root.path(), "fork", &identity("fork", Some(1), Some(5)), "0xab".into(), vec![], vec![], None).is_err());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"untouched");
        assert!(!dir.join("state.json").exists());
    }

    async fn with_rpc<F, Fut>(replies: Vec<(&'static str, Value, Value)>, run: F)
    where F: FnOnce(String) -> Fut, Fut: std::future::Future<Output = ()> {
        use axum::{routing::post, Json, Router};
        use std::sync::{Arc, Mutex};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rpc = format!("http://{}", listener.local_addr().unwrap());
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
        let pending = queue.clone();
        let router = Router::new().route("/", post(move |Json(req): Json<Value>| {
            let (method, params, result) = pending.lock().unwrap().pop_front().expect("unexpected RPC");
            async move {
                assert_eq!(req["method"], method);
                assert_eq!(req["params"], params);
                Json(json!({"jsonrpc":"2.0","id":1,"result":result}))
            }
        }));
        let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
        let serve = axum::serve(listener, router).with_graceful_shutdown(async { let _ = shutdown.await; });
        tokio::join!(async { serve.await.unwrap(); }, async { run(rpc).await; let _ = stop.send(()); });
        assert!(queue.lock().unwrap().is_empty(), "missing RPC call");
    }

    #[tokio::test]
    async fn node_restore_requires_boolean_true_and_snapshot_uses_evm_rpc() {
        let sequence = vec![
            ("anvil_loadState", json!(["0x12"]), json!(true)),
            ("anvil_loadState", json!(["0x12"]), json!(false)),
            ("anvil_loadState", json!(["0x12"]), json!("true")),
            ("evm_snapshot", json!([]), json!("0x1")),
        ];
        with_rpc(sequence, |rpc| async move {
            assert!(load_node_state(&rpc, "0x12").await.is_ok());
            assert!(load_node_state(&rpc, "0x12").await.is_err());
            assert!(load_node_state(&rpc, "0x12").await.is_err());
            assert_eq!(snapshot(&rpc).await.unwrap(), "0x1");
        }).await;
    }

    fn gzip_dump(json: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(json).unwrap();
        encoder.finish().unwrap()
    }

    fn hex_dump(bytes: &[u8]) -> String {
        format!("0x{}", ethers::utils::hex::encode(bytes))
    }

    #[tokio::test]
    async fn node_accounts_restore_sends_only_accounts_for_gzip_and_raw_json() {
        let accounts = json!({"0x0000000000000000000000000000000000000001": {"nonce": 1, "balance": "0x2", "code": "0x00", "storage": {"0x0": "0x3"}}});
        let full = serde_json::to_vec(&json!({
            "best_block_number": 42,
            "block": {"number": 42},
            "historical_states": {},
            "transactions": [],
            "accounts": accounts,
        })).unwrap();
        let only_accounts = hex_dump(&serde_json::to_vec(&json!({"accounts": accounts})).unwrap());
        let sequence = vec![
            ("anvil_loadState", json!([only_accounts]), json!(true)),
            ("anvil_loadState", json!([only_accounts]), json!(true)),
            ("anvil_loadState", json!([only_accounts]), json!(false)),
        ];
        with_rpc(sequence, |rpc| async move {
            assert!(load_node_accounts(&rpc, &hex_dump(&gzip_dump(&full))).await.is_ok());
            assert!(load_node_accounts(&rpc, &hex_dump(&full)).await.is_ok());
            assert!(load_node_accounts(&rpc, &hex_dump(&full)).await.is_err());
        }).await;
    }

    #[test]
    fn accounts_restore_rejects_invalid_or_oversized_dumps() {
        let full = br#"{"accounts": {}}"#;
        let mut corrupt = gzip_dump(full);
        corrupt.pop();
        let mut trailing = gzip_dump(full);
        trailing.push(0);
        for invalid in [
            "0xinvalid".into(),
            hex_dump(br#"[{}]"#),
            hex_dump(br#"{"transactions": []}"#),
            hex_dump(br#"{"accounts": null}"#),
            hex_dump(br#"{"accounts": {}, "accounts": {}}"#),
            hex_dump(&corrupt),
            hex_dump(&trailing),
        ] {
            assert!(accounts_dump_hex(&invalid, MAX_ACCOUNTS_DUMP_BYTES).is_err());
        }

        let mut large = full.to_vec();
        large.resize(1024, b' ');
        let compressed = gzip_dump(&large);
        let limit = compressed.len();
        assert!(limit < large.len());
        assert!(accounts_dump_hex(&hex_dump(&large), limit).unwrap_err().contains("too large"));
        assert!(accounts_dump_hex(&hex_dump(&compressed), limit).unwrap_err().contains("too large"));
        assert!(accounts_dump_hex(&hex_dump(&compressed), large.len()).is_ok());
    }

    #[tokio::test]
    async fn stale_dump_preserves_checkpoint_without_a_node() {
        use super::super::session::DesktopState;
        use std::sync::{Arc, Mutex};
        let mutations: Vec<fn(&mut DesktopState)> = vec![
            |s| s.workspace_epoch += 1,
            |s| s.network_epoch += 1,
            |s| s.workspace_ready = false,
            |s| s.workspace = s.workspace.join("other"),
            |s| s.network.profile_id = "other".into(),
            |s| s.rpc = "changed".into(),
            |s| s.network_identity = None,
            |s| s.profile_state_held = true,
            |s| s.profile_state_saved = true,
            |s| {
                let before = s.current_network_deployments();
                s.deployments.push(super::super::session::Deployment { name: "Fixture".into(), address: "0x1111111111111111111111111111111111111111".into() });
                assert_ne!(s.current_network_deployments(), before);
            },
        ];
        let root = tempfile::tempdir().unwrap();
        let who = identity("", None, None);
        save_profile_state(root.path(), "", &who, "0x1234".into(), vec![], vec![], None).unwrap();
        let path = profile_dir(root.path(), "").unwrap().join("state.json");
        let before = std::fs::read(&path).unwrap();
        for mutate in mutations {
            let mut state = DesktopState::new(root.path().to_owned(), 1.0);
            state.network_identity = Some(who.clone());
            state.checkpoint_revision = CheckpointRevision::from_bytes(&before);
            let shared = Arc::new(Mutex::new(state));
            let during_dump = shared.clone();
            let result = save_running_profile_with_dump(&shared, move |_| async move {
                mutate(&mut during_dump.lock().unwrap());
                Ok("0xabcd".into())
            }).await;
            assert!(result.is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        let mut state = DesktopState::new(root.path().to_owned(), 1.0);
        state.network_identity = Some(who.clone());
        state.checkpoint_revision = CheckpointRevision::from_bytes(&before);
        let shared = Arc::new(Mutex::new(state));
        // V2 has no artifact provenance. A current dump becomes a candidate, not a v2 overwrite.
        let error = save_running_profile_with_dump(&shared, |_| async { Ok("0xabcd".into()) }).await.unwrap_err();
        assert!(error.contains("candidate"));
        assert!(shared.lock().unwrap().profile_state_held);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let fresh = tempfile::tempdir().unwrap();
        let mut state = DesktopState::new(fresh.path().to_owned(), 1.0);
        state.network_identity = Some(who);
        state.checkpoint_revision = CheckpointRevision::Missing;
        let shared = Arc::new(Mutex::new(state));
        assert_eq!(save_running_profile_with_dump(&shared, |_| async { Ok("0xabcd".into()) }).await, Ok(true));
        assert_eq!(read_checkpoint(fresh.path(), "").unwrap().unwrap().0.state, "0xabcd");
    }

    #[tokio::test]
    async fn concurrent_saves_dump_and_publish_in_gate_order() {
        use super::super::session::DesktopState;
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
        let root = tempfile::tempdir().unwrap();
        let mut state = DesktopState::new(root.path().to_owned(), 1.0);
        state.network_identity = Some(identity("", None, None));
        state.checkpoint_revision = CheckpointRevision::Missing;
        let shared = Arc::new(Mutex::new(state));
        let (started, first_started) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let second_started = Arc::new(AtomicBool::new(false));
        let observed = second_started.clone();
        let first = save_running_profile_with_dump(&shared, |_| async move {
            started.send(()).unwrap();
            released.await.unwrap();
            Ok("0xaaaa".into())
        });
        let second = save_running_profile_with_dump(&shared, move |_| async move {
            observed.store(true, Ordering::SeqCst);
            Ok("0xbbbb".into())
        });
        let check_second = async {
            first_started.await.unwrap();
            let mut second = std::pin::pin!(second);
            std::future::poll_fn(|cx| {
                assert!(std::future::Future::poll(second.as_mut(), cx).is_pending());
                std::task::Poll::Ready(())
            }).await;
            assert!(!second_started.load(Ordering::SeqCst));
            release.send(()).unwrap();
            // The gate serializes the two saves: the later one wins in order.
            assert_eq!(second.await, Ok(true));
        };
        let (first_result, ()) = tokio::join!(first, check_second);
        assert_eq!(first_result, Ok(true));
        assert!(second_started.load(Ordering::SeqCst));
        assert_eq!(read_checkpoint(root.path(), "").unwrap().unwrap().0.state, "0xbbbb");
    }

    #[tokio::test]
    async fn stale_writer_cannot_replace_a_newer_checkpoint() {
        use super::super::session::DesktopState;
        use std::sync::{Arc, Mutex};
        let root = tempfile::tempdir().unwrap();
        let identity = identity("", None, None);
        let state = || {
            let mut state = DesktopState::new(root.path().to_owned(), 1.0);
            state.network_identity = Some(identity.clone());
            state.checkpoint_revision = CheckpointRevision::Missing;
            Arc::new(Mutex::new(state))
        };
        let first = state();
        let stale = state();
        assert_eq!(save_running_profile_with_dump(&first, |_| async { Ok("0xaaaa".into()) }).await, Ok(true));
        let target = profile_dir(root.path(), "").unwrap().join("state.json");
        let saved = std::fs::read(&target).unwrap();
        let error = save_running_profile_with_dump(&stale, |_| async { Ok("0xbbbb".into()) }).await.unwrap_err();
        assert!(error.contains("changed since boot") && error.contains("candidate"));
        assert!(stale.lock().unwrap().profile_state_held);
        assert_eq!(std::fs::read(&target).unwrap(), saved);
        let candidate = std::fs::read_dir(target.parent().unwrap()).unwrap().flatten()
            .map(|entry| entry.path()).find(|path| path.file_name().unwrap().to_string_lossy().starts_with("state.candidate-")).unwrap();
        let data: Value = serde_json::from_slice(&std::fs::read(candidate).unwrap()).unwrap();
        assert_eq!(data["state"], "0xbbbb");
        assert!(matches!(load_profile_state(root.path(), "", &identity, false), LoadOutcome::Deferred { .. }));
    }

    #[test]
    fn revision_cas_rejects_an_older_present_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let who = identity("", None, None);
        let bindings = SavedArtifactBindings { deployments: vec![], tabs: vec![] };
        let (temp, path) = prepare_artifact_profile_state(root.path(), "", &who, false, "0xaaaa".into(), bindings.clone(), None).unwrap();
        let first = publish_profile_state(temp, path.clone(), &who, CheckpointRevision::Missing).unwrap();
        let (temp, _) = prepare_artifact_profile_state(root.path(), "", &who, false, "0xbbbb".into(), bindings.clone(), None).unwrap();
        let second = publish_profile_state(temp, path.clone(), &who, first).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let (temp, _) = prepare_artifact_profile_state(root.path(), "", &who, false, "0xcccc".into(), bindings, None).unwrap();
        assert!(publish_profile_state(temp, path.clone(), &who, first).unwrap_err().contains("changed since boot"));
        assert_eq!(checkpoint_revision(&path).unwrap(), second);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[tokio::test]
    async fn duplicate_and_attached_tabs_round_trip_with_explicit_ids() {
        use super::super::session::{DesktopState, Document};
        use super::super::contract_state::{ArtifactId, Target};
        use std::sync::{Arc, Mutex};
        let root = tempfile::tempdir().unwrap();
        let mut state = DesktopState::new(root.path().to_owned(), 1.0);
        state.network_identity = Some(identity("", None, None));
        state.checkpoint_revision = CheckpointRevision::Missing;
        let address = format!("0x{}", "ab".repeat(20));
        let id = ArtifactId("cd".repeat(32));
        for _ in 0..2 {
            let mut doc = Document::new("Bank".into(), String::new(), 0);
            doc.artifact_id = Some(id.clone());
            doc.contract_view.target = Some(Target {
                artifact_id: Some(id.clone()), contract: "Bank".into(), address: address.clone(),
                deployment_id: None, network_epoch: state.network_epoch,
            });
            state.documents.push(doc);
        }
        let shared = Arc::new(Mutex::new(state));
        assert!(save_running_profile_with_dump(&shared, |_| async { Ok("0xbeef".into()) }).await.unwrap());
        assert!(!shared.lock().unwrap().profile_state_held);
        let dir = profile_dir(root.path(), "").unwrap();
        let data: Value = serde_json::from_slice(&std::fs::read(dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(data["metadata"]["tabs"].as_array().unwrap().len(), 2);
        assert_eq!(data["metadata"]["tabs"][0]["tab_source"], "attachment");
        assert_ne!(data["metadata"]["tabs"][0]["tab_id"], data["metadata"]["tabs"][1]["tab_id"]);
        let LoadOutcome::Restored { saved, .. } = load_profile_state(root.path(), "", &identity("", None, None), false) else { panic!("v3 tabs did not round trip") };
        assert_eq!(saved.artifact_bindings.unwrap().tabs.len(), 2);
    }

    #[tokio::test]
    async fn failed_dump_or_load_never_replaces_the_last_good_checkpoint() {
        let sequence = vec![
            ("anvil_dumpState", json!([]), Value::Null),
            ("anvil_dumpState", json!([]), json!("0x")),
            ("anvil_loadState", json!(["0x1234"]), json!(false)),
            ("evm_snapshot", json!([]), json!("0x2")),
        ];
        with_rpc(sequence, |rpc| async move {
            use super::super::session::DesktopState;
            use std::sync::{Arc, Mutex};
            let root = tempfile::tempdir().unwrap();
            let who = identity("", None, None);
            save_profile_state(root.path(), "", &who, "0x1234".into(), vec![("Old".into(), "0x42".into())], vec![], Some(SignerChoice::DevAccount { index: 0 })).unwrap();
            let path = profile_dir(root.path(), "").unwrap().join("state.json");
            let bytes = std::fs::read(&path).unwrap();
            let mut state = DesktopState::new(root.path().to_owned(), 1.0);
            state.rpc = rpc;
            state.network_identity = Some(who);
            state.checkpoint_revision = CheckpointRevision::from_bytes(&bytes);
            state.notice = "Previous switch failed.".into();
            let shared = Arc::new(Mutex::new(state));
            assert!(save_running_profile(&shared).await.is_err());
            assert!(save_running_profile(&shared).await.is_err());
            let mut state = Arc::try_unwrap(shared).ok().unwrap().into_inner().unwrap();
            super::super::apply_saved_state(&mut state, root.path()).await;
            assert!(state.profile_state_held);
            assert!(state.deployments.is_empty() && state.documents.is_empty() && state.saved_signer().is_none());
            assert_eq!(state.notice, "Previous switch failed.");
            assert!(state.logs.iter().any(|line| line.contains("could not be loaded")));
            assert!(state.logs.iter().all(|line| !line.contains("Resumed profile")));
            assert!(save_running_profile(&Arc::new(Mutex::new(state))).await.unwrap_err().contains("latest state was not saved"));
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }).await;
    }

    #[test]
    fn fresh_archive_rollback_only_moves_the_original_into_an_absent_destination() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(archive_for_fresh(root.path(), "fork").unwrap(), None);
        assert!(archive_for_fresh(root.path(), "../invalid").is_err());
        let original = identity("fork", Some(1), Some(11));
        save_profile_state(root.path(), "fork", &original, "0x12".into(), vec![], vec![], None).unwrap();
        let archive = archive_for_fresh(root.path(), "fork").unwrap().unwrap();
        assert!(restore_archived_profile(root.path(), "other", &archive).is_err());
        assert!(restore_archived_profile(root.path(), "fork", "fork.discarded-../other").is_err());
        restore_archived_profile(root.path(), "fork", &archive).unwrap();
        assert!(matches!(load_profile_state(root.path(), "fork", &original, true), LoadOutcome::Restored { .. }));
        let archive = archive_for_fresh(root.path(), "fork").unwrap().unwrap();
        let target = checked_profile_dir(root.path(), "fork", true).unwrap();
        assert!(restore_archived_profile(root.path(), "fork", &archive).is_err());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(target.with_file_name(archive).join("state.json").is_file());
    }

    #[test]
    fn invalid_profile_paths_cannot_create_or_archive_folders() {
        let root = tempfile::tempdir().unwrap();
        for id in ["../x", "a/b", "a\\b", "C:\\x", "/tmp/x", ".", "..", " ", " abc ", "nul", "com1", "a:b"] {
            let who = identity(id, Some(1), Some(5));
            assert!(save_profile_state(root.path(), id, &who, "0xab".into(), vec![], vec![], None).is_err());
            assert!(archive_profile_state(root.path(), id, "rejected").is_err());
        }
        assert!(!root.path().join(".chasm").exists());
        let dir = checked_profile_dir(root.path(), "fork", true).unwrap();
        assert!(archive_profile_state(root.path(), "fork", "../escape").is_err());
        assert!(dir.is_dir());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_folders_and_checkpoint_files_do_not_redirect_storage() {
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("state.json");
        std::fs::write(&sentinel, "untouched").unwrap();
        for rel in [".chasm", ".chasm/networks", ".chasm/networks/fork", ".chasm/networks/fork/state.json"] {
            let root = tempfile::tempdir().unwrap();
            let link = root.path().join(rel);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            let file = rel.ends_with("state.json");
            let target = if file { sentinel.as_path() } else { outside.path() };
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &link).unwrap();
            #[cfg(windows)]
            {
                let result = if file { std::os::windows::fs::symlink_file(target, &link) } else { std::os::windows::fs::symlink_dir(target, &link) };
                if let Err(error) = result {
                    if error.raw_os_error() == Some(1314) { return; } // Windows may not grant symlink creation.
                    panic!("{error}");
                }
            }
            let who = identity("fork", Some(1), Some(5));
            assert!(save_profile_state(root.path(), "fork", &who, "0xab".into(), vec![], vec![], None).is_err());
            assert!(matches!(load_profile_state(root.path(), "fork", &who, true), LoadOutcome::Deferred { .. }));
            if !file { assert!(archive_profile_state(root.path(), "fork", "discarded").is_err()); }
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"untouched");
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn local_tags_carry_the_session_so_restarts_never_collide() {
        let first = NetworkIdentity { anchor_hash: Some(format!("0x{}", "1a".repeat(32))), ..identity("", None, None) };
        let second = NetworkIdentity { anchor_hash: Some(format!("0x{}", "2b".repeat(32))), ..identity("", None, None) };
        assert_eq!(first.tag().slug(), "local-1a1a1a1a");
        assert_ne!(first.tag().slug(), second.tag().slug());
        // A fork's slug stays readable: its block already pins it.
        let fork = NetworkIdentity { anchor_hash: Some(format!("0x{}", "3c".repeat(32))), ..identity("mainnet", Some(1), Some(7)) };
        assert_eq!(fork.tag().slug(), "mainnet-7");
    }
}

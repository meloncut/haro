use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const VAULT_MANIFEST_FILENAME: &str = ".haro-vault.json";
pub const VAULT_POINTER_REL_PATH: &str = ".config/haro/vault.json";
pub const LEGACY_POINTER_REL_PATH: &str = ".wecom-digital-employee-rs/vault-pointer.json";
pub const LEGACY_DATA_DIR_NAME: &str = ".wecom-digital-employee-rs";
pub const DEFAULT_PORTABLE_DIR_NAME: &str = "haro";
pub const VAULT_ENV_KEYS: &[&str] = &["HARO_VAULT_ROOT", "HARO_HOME"];
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultLayoutRel {
    #[serde(default = "default_rel_data")]
    pub data: String,
    #[serde(default = "default_rel_conversations")]
    pub conversations: String,
    #[serde(default = "default_rel_orchestrator")]
    pub orchestrator: String,
    #[serde(default = "default_rel_personas")]
    pub personas: String,
    #[serde(default = "default_rel_tasks")]
    pub tasks: String,
    #[serde(default = "default_rel_code_repos")]
    pub code_repos: String,
    #[serde(default = "default_rel_skills")]
    pub skills: String,
    #[serde(default = "default_rel_credentials")]
    pub credentials: String,
    #[serde(default = "default_rel_ssh")]
    pub ssh: String,
    #[serde(default = "default_rel_cache")]
    pub cache: String,
}

fn default_rel_data() -> String {
    "data".into()
}
fn default_rel_conversations() -> String {
    "conversations".into()
}
fn default_rel_orchestrator() -> String {
    "conversations/orchestrator".into()
}
fn default_rel_personas() -> String {
    "conversations/personas".into()
}
fn default_rel_tasks() -> String {
    "tasks".into()
}
fn default_rel_code_repos() -> String {
    "code-repos".into()
}
fn default_rel_skills() -> String {
    "skills".into()
}
fn default_rel_credentials() -> String {
    "credentials".into()
}
fn default_rel_ssh() -> String {
    "credentials/ssh".into()
}
fn default_rel_cache() -> String {
    "cache".into()
}

impl Default for VaultLayoutRel {
    fn default() -> Self {
        Self {
            data: default_rel_data(),
            conversations: default_rel_conversations(),
            orchestrator: default_rel_orchestrator(),
            personas: default_rel_personas(),
            tasks: default_rel_tasks(),
            code_repos: default_rel_code_repos(),
            skills: default_rel_skills(),
            credentials: default_rel_credentials(),
            ssh: default_rel_ssh(),
            cache: default_rel_cache(),
        }
    }
}

fn sanitize_rel_subpath(raw: &str, fallback: &str) -> String {
    let trimmed_outer = raw.trim();
    if trimmed_outer.starts_with('/') {
        return fallback.to_string();
    }
    let trimmed = trimmed_outer.trim_matches('/');
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let p = Path::new(trimmed);
    if p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return fallback.to_string();
    }
    trimmed.to_string()
}

impl VaultLayoutRel {
    pub fn sanitized(&self) -> Self {
        Self {
            data: sanitize_rel_subpath(&self.data, "data"),
            conversations: sanitize_rel_subpath(&self.conversations, "conversations"),
            orchestrator: sanitize_rel_subpath(&self.orchestrator, "conversations/orchestrator"),
            personas: sanitize_rel_subpath(&self.personas, "conversations/personas"),
            tasks: sanitize_rel_subpath(&self.tasks, "tasks"),
            code_repos: sanitize_rel_subpath(&self.code_repos, "code-repos"),
            skills: sanitize_rel_subpath(&self.skills, "skills"),
            credentials: sanitize_rel_subpath(&self.credentials, "credentials"),
            ssh: sanitize_rel_subpath(&self.ssh, "credentials/ssh"),
            cache: sanitize_rel_subpath(&self.cache, "cache"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultManifest {
    #[serde(default = "default_manifest_version")]
    pub version: u32,
    #[serde(default)]
    pub vault_id: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub layout: VaultLayoutRel,
}

fn default_manifest_version() -> u32 {
    1
}

impl Default for VaultManifest {
    fn default() -> Self {
        Self {
            version: 1,
            vault_id: format!("haro-vault-{}", uuid_like_short()),
            created_at: chrono::Utc::now().timestamp_millis(),
            layout: VaultLayoutRel::default(),
        }
    }
}

fn digest_hex_prefix(bytes: &[u8], hex_chars: usize) -> String {
    let mut out = String::with_capacity(hex_chars.min(bytes.len() * 2));
    for b in bytes {
        if out.len() >= hex_chars {
            break;
        }
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out.truncate(hex_chars);
    out
}

fn uuid_like_short() -> String {
    let mut hasher = Sha256::new();
    hasher.update(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
            .to_le_bytes(),
    );
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    digest_hex_prefix(digest.as_slice(), 12)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultPointer {
    #[serde(default = "default_manifest_version")]
    pub version: u32,
    pub vault_root: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultPaths {
    pub root: PathBuf,
    pub layout: VaultLayoutRel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimePaths {
    Vault(Box<VaultPaths>),
    Legacy { data_dir: PathBuf },
}

impl RuntimePaths {
    pub fn vault(&self) -> Option<&VaultPaths> {
        match self {
            Self::Vault(v) => Some(v.as_ref()),
            Self::Legacy { .. } => None,
        }
    }

    pub fn vault_root(&self) -> Option<&Path> {
        self.vault().map(VaultPaths::root)
    }

    pub fn data_dir(&self) -> PathBuf {
        match self {
            Self::Vault(v) => v.data_dir(),
            Self::Legacy { data_dir } => data_dir.clone(),
        }
    }

    pub fn cache_dir(&self) -> PathBuf {
        match self {
            Self::Vault(v) => v.cache_dir(),
            Self::Legacy { data_dir } => data_dir.clone(),
        }
    }

    pub fn mcp_socket_path(&self) -> PathBuf {
        match self {
            Self::Vault(v) => v.unix_socket_path("haro-mcp.sock"),
            Self::Legacy { data_dir } => effective_unix_socket_path(data_dir, "haro-mcp.sock"),
        }
    }

    pub fn mcp_windows_bridge_path(&self) -> PathBuf {
        self.cache_dir().join("haro-mcp-win.json")
    }

    pub fn sensitive_roots(&self) -> Vec<PathBuf> {
        match self {
            Self::Vault(v) => v.sensitive_roots(),
            Self::Legacy { data_dir } => vec![data_dir.clone()],
        }
    }

    pub fn ensure_ready(&self) -> Result<()> {
        match self {
            Self::Vault(v) => v.ensure_layout(),
            Self::Legacy { data_dir } => {
                std::fs::create_dir_all(data_dir)?;
                Ok(())
            }
        }
    }
}

/// 跨平台解析当前用户主目录：优先 `HOME`，其次 Windows 的 `USERPROFILE`，再回退 `HOMEDRIVE` + `HOMEPATH`。
pub fn host_home_dir() -> Option<PathBuf> {
    for key in ["HOME", "USERPROFILE"] {
        if let Some(val) = std::env::var_os(key).filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(val));
        }
    }
    let drive = std::env::var("HOMEDRIVE").ok()?;
    let path = std::env::var("HOMEPATH").ok()?;
    let combined = format!("{}{}", drive.trim(), path.trim());
    if combined.is_empty() {
        None
    } else {
        Some(PathBuf::from(combined))
    }
}

pub fn host_home_dir_string() -> String {
    host_home_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string())
}

fn is_windows_drive_root(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

pub fn expand_home_tilde(raw: &str, home_override: Option<&Path>) -> String {
    let trimmed = raw.trim();
    let home_str = home_override
        .map(|p| p.to_string_lossy().to_string())
        .or_else(|| host_home_dir().map(|p| p.to_string_lossy().to_string()))
        .unwrap_or_default();
    if home_str.is_empty() {
        return trimmed.to_string();
    }
    let clean_home = if home_str.len() > 1 && !is_windows_drive_root(&home_str) {
        home_str.trim_end_matches(['/', '\\'])
    } else {
        home_str.as_str()
    };
    if trimmed == "~" {
        return clean_home.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        let sep = if clean_home.contains('\\') && !clean_home.contains('/') {
            '\\'
        } else {
            '/'
        };
        return format!("{clean_home}{sep}{rest}");
    }
    trimmed.to_string()
}

pub fn normalize_dir_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s.len() > 1 && !is_windows_drive_root(&s) {
        let trimmed = s.trim_end_matches(['/', '\\']);
        if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
            PathBuf::from(format!("{trimmed}\\"))
        } else {
            PathBuf::from(trimmed)
        }
    } else {
        path.to_path_buf()
    }
}

pub fn sanitize_bot_dir_segment(bot_id: &str) -> String {
    let mut out = String::new();
    for ch in bot_id.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let clean = out.trim_matches('-');
    if clean.is_empty() || clean == "." || clean == ".." {
        "orchestrator".into()
    } else {
        clean.to_string()
    }
}

impl VaultPaths {
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let norm_root = normalize_dir_path(root.as_ref());
        let manifest_path = norm_root.join(VAULT_MANIFEST_FILENAME);
        let layout = std::fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<VaultManifest>(&raw).ok())
            .map(|m| m.layout.sanitized())
            .unwrap_or_default();
        Self {
            root: norm_root,
            layout,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root.join(VAULT_MANIFEST_FILENAME)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join(&self.layout.data)
    }

    pub fn state_db_path(&self) -> PathBuf {
        self.data_dir().join("state.db")
    }

    pub fn memory_md_path(&self) -> PathBuf {
        self.data_dir().join("MEMORY.md")
    }

    pub fn config_json_path(&self) -> PathBuf {
        self.data_dir().join("config.json")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir().join("backups")
    }

    pub fn conversations_dir(&self) -> PathBuf {
        self.root.join(&self.layout.conversations)
    }

    pub fn orchestrator_dir(&self) -> PathBuf {
        self.root.join(&self.layout.orchestrator)
    }

    pub fn personas_dir(&self) -> PathBuf {
        self.root.join(&self.layout.personas)
    }

    pub fn bot_conversation_dir(&self, bot_id: Option<&str>, is_primary: bool) -> PathBuf {
        let Some(id) = bot_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.orchestrator_dir();
        };
        let mut safe = sanitize_bot_dir_segment(id);
        if !is_primary && matches!(safe.as_str(), "orchestrator" | "personas") {
            safe = format!("bot-{safe}");
        }
        let per_bot = self.conversations_dir().join(&safe);
        if !is_primary || per_bot.is_dir() {
            return per_bot;
        }
        self.orchestrator_dir()
    }

    pub fn tasks_dir(&self) -> PathBuf {
        self.root.join(&self.layout.tasks)
    }

    pub fn code_repos_dir(&self) -> PathBuf {
        self.root.join(&self.layout.code_repos)
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.root.join(&self.layout.skills)
    }

    pub fn credentials_dir(&self) -> PathBuf {
        self.root.join(&self.layout.credentials)
    }

    pub fn ssh_dir(&self) -> PathBuf {
        self.root.join(&self.layout.ssh)
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.root.join(&self.layout.cache)
    }

    pub fn instance_lock_path(&self) -> PathBuf {
        self.cache_dir().join("haro.lock")
    }

    pub fn restart_lock_path(&self) -> PathBuf {
        self.cache_dir().join("haro-restart.lock")
    }

    pub fn restart_log_path(&self) -> PathBuf {
        self.cache_dir().join("last-restart.log")
    }

    pub fn unix_socket_path(&self, filename: &str) -> PathBuf {
        effective_unix_socket_path(&self.cache_dir(), filename)
    }

    pub fn sensitive_roots(&self) -> Vec<PathBuf> {
        vec![self.data_dir(), self.credentials_dir(), self.cache_dir()]
    }

    pub fn is_vault_root(dir: &Path) -> bool {
        dir.join(VAULT_MANIFEST_FILENAME).is_file()
            || (dir.join("data").is_dir() && dir.join("conversations").is_dir())
    }

    pub fn is_legacy_workspace_root(dir: &Path) -> bool {
        if Self::is_vault_root(dir)
            || dir.join("conversations").is_dir()
            || dir.join("tasks").is_dir()
            || dir.join("code-repos").is_dir()
        {
            return false;
        }
        dir.join("wecom-orchestrator-hub").is_dir() || dir.join("wecom-tasks").is_dir()
    }

    pub fn detect_from_data_dir(data_dir: &Path) -> Option<Self> {
        let norm = normalize_dir_path(data_dir);
        let parent = norm.parent()?;
        if !parent.join(VAULT_MANIFEST_FILENAME).is_file() {
            return None;
        }
        let candidate = Self::from_root(parent);
        if normalize_dir_path(&candidate.data_dir()) == norm {
            Some(candidate)
        } else {
            None
        }
    }

    pub fn ensure_layout(&self) -> Result<()> {
        for dir in [
            self.root(),
            &self.data_dir(),
            &self.backups_dir(),
            &self.conversations_dir(),
            &self.orchestrator_dir(),
            &self.personas_dir(),
            &self.tasks_dir(),
            &self.code_repos_dir(),
            &self.skills_dir(),
            &self.credentials_dir(),
            &self.ssh_dir(),
            &self.cache_dir(),
        ] {
            std::fs::create_dir_all(dir)?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                self.credentials_dir(),
                std::fs::Permissions::from_mode(0o700),
            );
            let _ = std::fs::set_permissions(self.ssh_dir(), std::fs::Permissions::from_mode(0o700));
        }

        let manifest_path = self.manifest_path();
        if !manifest_path.exists() {
            let manifest = VaultManifest {
                layout: self.layout.sanitized(),
                ..VaultManifest::default()
            };
            let raw = serde_json::to_string_pretty(&manifest)?;
            write_atomic_file(&manifest_path, raw.as_bytes(), false)?;
        }
        Ok(())
    }
}

pub fn effective_unix_socket_path(cache_dir: &Path, filename: &str) -> PathBuf {
    let direct = cache_dir.join(filename);
    if direct.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
        return direct;
    }
    let mut hasher = Sha256::new();
    hasher.update(cache_dir.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let short = digest_hex_prefix(digest.as_slice(), 12);
    PathBuf::from(format!("/tmp/haro-run-{short}")).join(filename)
}

pub fn write_atomic_file(path: &Path, content: &[u8], owner_only: bool) -> Result<()> {
    #[cfg(not(unix))]
    let _ = owner_only;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    );
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tmp");
    let tmp_path = path.with_file_name(format!(".{file_name}.{nonce}.tmp"));
    std::fs::write(&tmp_path, content)?;
    #[cfg(unix)]
    if owner_only {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

pub fn read_pointer_file(path: &Path, home_override: Option<&Path>) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(path).ok()?;
    let ptr: VaultPointer = serde_json::from_str(&raw).ok()?;
    let expanded = expand_home_tilde(&ptr.vault_root, home_override);
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = normalize_dir_path(Path::new(trimmed));
    if candidate.is_dir()
        || candidate.join(VAULT_MANIFEST_FILENAME).is_file()
        || candidate.join("data").is_dir()
    {
        Some(candidate)
    } else {
        None
    }
}

pub fn write_vault_pointer(home: &Path, vault_root: &Path) -> Result<()> {
    let ptr = VaultPointer {
        version: 1,
        vault_root: normalize_dir_path(vault_root).to_string_lossy().to_string(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    let raw = serde_json::to_string_pretty(&ptr)?;
    write_atomic_file(&home.join(VAULT_POINTER_REL_PATH), raw.as_bytes(), false)
}

pub fn resolve_active_vault_root_in(
    home: Option<&Path>,
    env_override: Option<&str>,
) -> Option<PathBuf> {
    if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = expand_home_tilde(raw, home);
        if !expanded.is_empty() {
            return Some(normalize_dir_path(Path::new(&expanded)));
        }
    }

    let home_dir = home?;
    for rel in [VAULT_POINTER_REL_PATH, LEGACY_POINTER_REL_PATH] {
        if let Some(p) = read_pointer_file(&home_dir.join(rel), Some(home_dir)) {
            return Some(p);
        }
    }

    let default_vault = home_dir.join(DEFAULT_PORTABLE_DIR_NAME);
    if default_vault.join(VAULT_MANIFEST_FILENAME).is_file() {
        return Some(default_vault);
    }
    None
}

pub fn resolve_runtime_paths_in(
    home: Option<&Path>,
    env_override: Option<&str>,
) -> RuntimePaths {
    if let Some(vault_root) = resolve_active_vault_root_in(home, env_override) {
        return RuntimePaths::Vault(Box::new(VaultPaths::from_root(vault_root)));
    }
    let base = home
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    RuntimePaths::Legacy {
        data_dir: base.join(LEGACY_DATA_DIR_NAME),
    }
}

fn read_vault_env_override() -> Option<String> {
    for key in VAULT_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn resolve_runtime_paths() -> RuntimePaths {
    let home = host_home_dir();
    let env_override = read_vault_env_override();
    resolve_runtime_paths_in(home.as_deref(), env_override.as_deref())
}

pub fn resolve_active_vault_root_with_home(home: &str) -> Option<PathBuf> {
    let env_override = read_vault_env_override();
    let home_path = Path::new(home);
    resolve_active_vault_root_in(Some(home_path), env_override.as_deref())
}

pub fn sensitive_roots_for_data_dir(data_dir: &Path) -> Vec<PathBuf> {
    if let Some(vault) = VaultPaths::detect_from_data_dir(data_dir) {
        return vault.sensitive_roots();
    }
    if let RuntimePaths::Vault(vault) = resolve_runtime_paths()
        && normalize_dir_path(&vault.data_dir()) == normalize_dir_path(data_dir)
    {
        return vault.sensitive_roots();
    }
    vec![data_dir.to_path_buf()]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultSshEnv {
    pub ssh_dir: PathBuf,
    pub git_ssh_command: String,
    pub key_files: Vec<PathBuf>,
    pub config_file: Option<PathBuf>,
    pub known_hosts_file: Option<PathBuf>,
}

fn posix_shell_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn looks_like_ssh_private_key(path: &Path, filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    if lower.starts_with('.')
        || lower.ends_with(".pub")
        || matches!(
            lower.as_str(),
            "config"
                | "ssh_config"
                | "known_hosts"
                | "known_hosts.old"
                | "authorized_keys"
                | "environment"
                | "rc"
                | "readme"
                | "readme.md"
        )
        || lower.ends_with(".md")
        || lower.ends_with(".txt")
    {
        return false;
    }

    let mut head = [0u8; 64];
    if let Ok(mut fh) = std::fs::File::open(path)
        && let Ok(n) = fh.read(&mut head)
    {
        let preview = String::from_utf8_lossy(&head[..n]);
        if preview.starts_with("-----BEGIN ") && preview.contains("PRIVATE KEY") {
            return true;
        }
        if preview.contains("PRIVATE KEY-----") {
            return true;
        }
    }

    lower.starts_with("id_") && !lower.contains('.')
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
}

pub fn resolve_ssh_env(ssh_dir: &Path) -> Option<VaultSshEnv> {
    if !ssh_dir.is_dir() {
        return None;
    }
    let meta = std::fs::symlink_metadata(ssh_dir).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }

    let mut entries: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry in std::fs::read_dir(ssh_dir).ok()?.flatten() {
        let path = entry.path();
        let Ok(m) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !m.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        entries.insert(name, path);
    }

    let config_file = entries
        .get("config")
        .or_else(|| entries.get("ssh_config"))
        .cloned();
    let known_hosts_file = entries.get("known_hosts").cloned();

    let mut key_files = Vec::new();
    for (name, path) in &entries {
        if looks_like_ssh_private_key(path, name) {
            key_files.push(path.clone());
        }
    }

    if key_files.is_empty() && config_file.is_none() {
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = ssh_dir.parent() {
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::set_permissions(ssh_dir, std::fs::Permissions::from_mode(0o700));
        for key in &key_files {
            let _ = std::fs::set_permissions(key, std::fs::Permissions::from_mode(0o600));
        }
        if let Some(cfg) = &config_file {
            let _ = std::fs::set_permissions(cfg, std::fs::Permissions::from_mode(0o600));
        }
        if let Some(kh) = &known_hosts_file {
            let _ = std::fs::set_permissions(kh, std::fs::Permissions::from_mode(0o644));
        }
    }

    let mut parts = vec!["ssh".to_string()];
    if let Some(cfg) = &config_file {
        parts.push("-F".into());
        parts.push(posix_shell_quote(&cfg.to_string_lossy()));
    }
    for key in &key_files {
        parts.push("-i".into());
        parts.push(posix_shell_quote(&key.to_string_lossy()));
    }
    if !key_files.is_empty() && config_file.is_none() {
        parts.push("-o".into());
        parts.push("IdentitiesOnly=yes".into());
    }
    if let Some(kh) = &known_hosts_file {
        let kh_str = kh.to_string_lossy();
        let opt_val = if kh_str.chars().any(char::is_whitespace) {
            let escaped = kh_str.replace('"', "\\\"");
            format!("UserKnownHostsFile=\"{escaped}\"")
        } else {
            format!("UserKnownHostsFile={kh_str}")
        };
        parts.push("-o".into());
        parts.push(posix_shell_quote(&opt_val));
    }

    Some(VaultSshEnv {
        ssh_dir: ssh_dir.to_path_buf(),
        git_ssh_command: parts.join(" "),
        key_files,
        config_file,
        known_hosts_file,
    })
}

pub fn resolve_active_ssh_env() -> Option<VaultSshEnv> {
    let runtime = resolve_runtime_paths();
    let vault = runtime.vault()?;
    resolve_ssh_env(&vault.ssh_dir())
}

pub fn apply_ssh_env_to_std_command(cmd: &mut std::process::Command, ssh: Option<&VaultSshEnv>) {
    if let Some(env_cfg) = ssh {
        cmd.env("GIT_SSH_COMMAND", &env_cfg.git_ssh_command);
        cmd.env("HARO_SSH_DIR", &env_cfg.ssh_dir);
    }
}

pub fn apply_ssh_env_to_tokio_command(
    cmd: &mut tokio::process::Command,
    ssh: Option<&VaultSshEnv>,
) {
    if let Some(env_cfg) = ssh {
        cmd.env("GIT_SSH_COMMAND", &env_cfg.git_ssh_command);
        cmd.env("HARO_SSH_DIR", &env_cfg.ssh_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn resolve_active_vault_priority_and_legacy_fallback() {
        let uniq = format!(
            "haro-vault-res-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let tmp = std::env::temp_dir().join(uniq);
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();

        // 1. 既无环境变量、也无指针与 ~/haro/.haro-vault.json -> 回退传统 ~/.wecom-digital-employee-rs
        let legacy = resolve_runtime_paths_in(Some(&home), None);
        assert_eq!(legacy.data_dir(), home.join(".wecom-digital-employee-rs"));
        assert!(legacy.vault().is_none());

        // 2. 创建 ~/haro/.haro-vault.json 后自动识别为便携仓
        let default_vault = home.join("haro");
        let paths = VaultPaths::from_root(&default_vault);
        paths.ensure_layout().unwrap();
        assert!(default_vault.join(".haro-vault.json").is_file());
        let auto = resolve_runtime_paths_in(Some(&home), None);
        assert_eq!(auto.vault_root(), Some(default_vault.as_path()));
        assert_eq!(auto.data_dir(), default_vault.join("data"));
        assert_eq!(auto.cache_dir(), default_vault.join("cache"));
        assert_eq!(auto.sensitive_roots().len(), 3);

        // 3. 写入指针到自定义位置后，优先按指针定位
        let custom_vault = tmp.join("portable-ssd/haro");
        VaultPaths::from_root(&custom_vault).ensure_layout().unwrap();
        write_vault_pointer(&home, &custom_vault).unwrap();
        let pointed = resolve_runtime_paths_in(Some(&home), None);
        assert_eq!(pointed.vault_root(), Some(custom_vault.as_path()));

        // 4. 环境变量优先级最高
        let env_vault = tmp.join("env-override/haro");
        std::fs::create_dir_all(&env_vault).unwrap();
        let overridden =
            resolve_runtime_paths_in(Some(&home), Some(&env_vault.to_string_lossy()));
        assert_eq!(overridden.vault_root(), Some(env_vault.as_path()));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn ssh_env_enforces_permissions_and_falls_back_when_empty() {
        let uniq = format!(
            "haro-vault-ssh-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let tmp = std::env::temp_dir().join(uniq);
        let vault = VaultPaths::from_root(tmp.join("haro"));
        vault.ensure_layout().unwrap();

        // 空 credentials/ssh 或仅含 known_hosts 时必须安全回退系统 ~/.ssh
        assert!(resolve_ssh_env(&vault.ssh_dir()).is_none());
        std::fs::write(vault.ssh_dir().join("known_hosts"), "github.com ssh-ed25519 AAAA\n")
            .unwrap();
        assert!(resolve_ssh_env(&vault.ssh_dir()).is_none());

        // 写入专用私钥后自动修正权限并构造安全 GIT_SSH_COMMAND
        let key_path = vault.ssh_dir().join("id_ed25519_haro");
        std::fs::write(
            &key_path,
            "-----BEGIN OPENSSH PRIVATE KEY-----\ndummy-test-key\n-----END OPENSSH PRIVATE KEY-----\n",
        )
        .unwrap();
        std::fs::write(vault.ssh_dir().join("id_ed25519_haro.pub"), "ssh-ed25519 AAAA\n")
            .unwrap();
        #[cfg(unix)]
        {
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::set_permissions(vault.ssh_dir(), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        let ssh_env = resolve_ssh_env(&vault.ssh_dir()).expect("should activate dedicated ssh");
        assert_eq!(ssh_env.key_files, vec![key_path.clone()]);
        assert!(ssh_env.git_ssh_command.contains("IdentitiesOnly=yes"));
        assert!(ssh_env.git_ssh_command.contains("id_ed25519_haro"));
        assert!(ssh_env.git_ssh_command.contains("UserKnownHostsFile="));

        #[cfg(unix)]
        {
            let key_mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            let dir_mode = std::fs::metadata(vault.ssh_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(key_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn long_cache_socket_falls_back_under_unix_path_limit() {
        let long_cache = PathBuf::from(format!("/tmp/{}", "a".repeat(120))).join("cache");
        let resolved = effective_unix_socket_path(&long_cache, "haro-mcp.sock");
        assert!(resolved.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES);
        assert_eq!(resolved.file_name().unwrap(), "haro-mcp.sock");

        let short_vault = VaultPaths::from_root("/Users/mafty/haro");
        let direct = short_vault.unix_socket_path("haro-mcp.sock");
        assert_eq!(direct, PathBuf::from("/Users/mafty/haro/cache/haro-mcp.sock"));
        assert!(direct.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES);
    }

    #[test]
    fn vault_layout_rejects_absolute_relpaths_reserves_subdirs_and_quotes_ssh_spaces() {
        assert_eq!(sanitize_rel_subpath("/etc/passwd", "data"), "data");
        assert_eq!(sanitize_rel_subpath("../escape", "cache"), "cache");
        assert_eq!(sanitize_rel_subpath("custom/sub/", "tasks"), "custom/sub");

        let uniq = format!(
            "haro vault space-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let tmp = std::env::temp_dir().join(uniq);
        let vault = VaultPaths::from_root(tmp.join("my vault"));
        vault.ensure_layout().unwrap();

        assert_eq!(
            vault.bot_conversation_dir(Some("personas"), false),
            vault.conversations_dir().join("bot-personas")
        );
        assert_eq!(
            vault.bot_conversation_dir(Some("orchestrator"), false),
            vault.conversations_dir().join("bot-orchestrator")
        );
        assert_eq!(
            vault.bot_conversation_dir(Some("---"), false),
            vault.conversations_dir().join("bot-orchestrator")
        );

        let key = vault.ssh_dir().join("id_ed25519");
        std::fs::write(&key, "-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n").unwrap();
        std::fs::write(vault.ssh_dir().join("known_hosts"), "github.com ssh-ed25519 AAAA\n")
            .unwrap();
        let ssh = resolve_ssh_env(&vault.ssh_dir()).unwrap();
        assert!(ssh.git_ssh_command.contains("UserKnownHostsFile=\""));

        let _ = std::fs::remove_dir_all(tmp);
    }
}

pub mod channel_descriptor;
#[cfg(test)]
mod legacy_bot_tests;
pub mod hub_env;
pub mod catalog;
pub mod config;
pub mod group_chat;
pub mod db;
pub mod events;
pub mod identity;
pub mod mcp_schema;
pub mod memory;
pub mod context;
pub mod model;
pub mod vault;
#[cfg(test)]
mod overseas_tests;

pub use config::{
    default_bot_permission_groups, desktop_dm_bot_id, desktop_dm_chat_id, desktop_dm_session_key,
    infer_channel_kind_from_session_key, is_desktop_dm_session_key, mask_secret_token,
    normalize_owner_user_ids, normalize_telegram_username, redact_proxy_credentials,
    validate_proxy_url_format, AppSettings, BotChannelConfig, BotPermissionGroup, BotProfile,
    ChannelWindowConfig, EffectivePermission, KookConfig, SpaceGovernanceSettings, TelegramConfig,
    DESKTOP_DM_PREFIX, DESKTOP_OWNER_PREFIX, GUEST_GROUP_ID, PRIMARY_CHANNEL_ID, READONLY_GROUP_ID,
    SUPER_ADMIN_GROUP_ID,
};
pub use db::{
    local_date_from_ms, local_tz_offset_minutes, BootResumePlan, BotSessionBinding,
    CalendarDayCount, MessagesCalendarResult, MessagesWindowResult, Store, TaskSteerEntry,
    DEFAULT_MAX_BOOT_AUTO_RESUMES,
};
pub use events::{EventBus, HubEvent};
pub use identity::{
    approval_action_zh, clean_task_display_title, friendly_masked_group_label,
    friendly_masked_user_label, is_opaque_id, normalized_owner_label,
    resolve_session_display_name, resolve_source_display_name, resolve_user_display_name,
    tail_tag, task_status_zh,
};
pub use memory::{
    classify_heading, normalize_skill_name, validate_skill_markdown, validate_skill_name,
    MemorySection, MemoryStore, SkillFrontmatter,
};
pub use model::*;
pub use vault::{
    apply_ssh_env_to_std_command, apply_ssh_env_to_tokio_command, effective_unix_socket_path,
    host_home_dir, host_home_dir_string, resolve_active_ssh_env, resolve_runtime_paths,
    resolve_runtime_paths_in, resolve_ssh_env, sanitize_bot_dir_segment,
    sensitive_roots_for_data_dir, write_atomic_file, write_vault_pointer, RuntimePaths,
    VaultLayoutRel, VaultManifest, VaultPaths, VaultPointer, VaultSshEnv,
    DEFAULT_PORTABLE_DIR_NAME, LEGACY_DATA_DIR_NAME, MAX_UNIX_SOCKET_PATH_BYTES,
    VAULT_ENV_KEYS, VAULT_MANIFEST_FILENAME,
};

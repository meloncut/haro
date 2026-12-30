//! Workspace resolution and legacy path compatibility.
use super::*;
impl AppSettings {
    /// 展开 `~` 与 `~/` 前缀为宿主 HOME 目录，非波浪线路径原样去除首尾空白。
    pub fn expand_tilde_path(raw: &str) -> String {
        crate::vault::expand_home_tilde(raw, None)
    }

    pub fn default_dev_skills_config_path() -> Option<PathBuf> {
        crate::vault::host_home_dir().map(|h| h.join(".development-skills/config.json"))
    }

    /// 规范化目录路径：展开 `~` 并去掉非根路径末尾的 `/` 或 `\`。
    pub(super) fn normalize_dir_str(raw: &str) -> String {
        let expanded = Self::expand_tilde_path(raw);
        if expanded.len() > 1 {
            let trimmed = expanded.trim_end_matches(['/', '\\']);
            if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
                format!("{trimmed}\\")
            } else {
                trimmed.to_string()
            }
        } else {
            expanded
        }
    }

    pub(super) fn join_subpath(root: &str, child: &str) -> String {
        let trimmed = Self::normalize_dir_str(root);
        let clean_child = child.trim_matches(['/', '\\']);
        if trimmed.is_empty() {
            return clean_child.to_string();
        }
        if trimmed == "/" {
            format!("/{clean_child}")
        } else if trimmed.ends_with('\\') {
            format!("{trimmed}{}", clean_child.replace('/', "\\"))
        } else if trimmed.contains('\\') && !trimmed.contains('/') {
            format!("{trimmed}\\{}", clean_child.replace('/', "\\"))
        } else {
            format!("{trimmed}/{clean_child}")
        }
    }

    pub(super) fn infer_vault_root_from_orch(orch: &str) -> Option<String> {
        if let Some(p) = orch
            .strip_suffix("/wecom-orchestrator-hub")
            .filter(|p| !p.is_empty())
        {
            return Some(p.to_string());
        }
        if let Some((parent, tail)) = orch.rsplit_once("/conversations/")
            && !parent.is_empty()
            && !tail.is_empty()
            && !tail.contains('/')
        {
            return Some(parent.to_string());
        }
        None
    }

    /// 从兼容旧版或便携版的总管目录与任务目录反推共享工作空间总目录。
    pub fn infer_workspace_root_from_paths(orch_ws: &str, tasks_root: &str) -> Option<String> {
        let orch = Self::normalize_dir_str(orch_ws);
        let tasks = Self::normalize_dir_str(tasks_root);
        let orch_parent = Self::infer_vault_root_from_orch(&orch);
        let tasks_parent = tasks
            .strip_suffix("/wecom-tasks")
            .or_else(|| tasks.strip_suffix("/tasks"))
            .filter(|p| !p.is_empty())
            .map(str::to_string);

        match (orch_parent, tasks_parent) {
            (Some(p1), Some(p2)) if p1 == p2 => Some(p1),
            (_, Some(p2)) => Some(p2),
            (Some(p1), None) => Some(p1),
            _ => None,
        }
    }

    pub(super) fn host_default_workspace_root() -> String {
        let home = crate::vault::host_home_dir_string();
        if let Some(vault_root) = crate::vault::resolve_active_vault_root_with_home(&home) {
            return vault_root.to_string_lossy().to_string();
        }
        let legacy_ws = Path::new(&home).join("workspace");
        let legacy_data = Path::new(&home).join(crate::vault::LEGACY_DATA_DIR_NAME);
        if crate::vault::VaultPaths::is_legacy_workspace_root(&legacy_ws) || legacy_data.exists() {
            return Self::join_subpath(&home, "workspace");
        }
        Self::join_subpath(&home, crate::vault::DEFAULT_PORTABLE_DIR_NAME)
    }

    /// 判断给定总目录是否显式/实际处于旧版 `~/workspace/{wecom-orchestrator-hub,wecom-tasks}` 布局。
    pub(super) fn uses_legacy_subpaths_for_root(
        ws_root: &str,
        bot: Option<&BotProfile>,
        app_orch: &str,
        app_tasks: &str,
    ) -> bool {
        let ws_path = Path::new(ws_root);
        if crate::vault::VaultPaths::is_vault_root(ws_path) {
            return false;
        }
        if crate::vault::VaultPaths::is_legacy_workspace_root(ws_path) {
            return true;
        }
        let check_legacy = |raw: &str| {
            let norm = Self::normalize_dir_str(raw);
            norm.ends_with("/wecom-orchestrator-hub") || norm.ends_with("/wecom-tasks")
        };
        if let Some(b) = bot {
            if Self::normalize_dir_str(&b.workspace_root).is_empty()
                && (check_legacy(&b.orchestrator_workspace) || check_legacy(&b.tasks_workspace_root))
            {
                return true;
            }
            return false;
        }
        Self::normalize_dir_str(ws_root).is_empty()
            && (check_legacy(app_orch) || check_legacy(app_tasks))
    }

    /// 全局默认工作空间总目录（多机器人开启时返回纯净宿主默认总目录，避免被主机器人覆盖值污染）。
    pub fn default_workspace_root(&self) -> String {
        if self.bots.is_empty() {
            let direct = Self::normalize_dir_str(&self.workspace_root);
            if !direct.is_empty() {
                return direct;
            }
            if let Some(inferred) = Self::infer_workspace_root_from_paths(
                &self.orchestrator_workspace,
                &self.tasks_workspace_root,
            ) {
                return inferred;
            }
        }
        Self::host_default_workspace_root()
    }

    /// 解析生效的工作空间总目录：BotProfile.workspace_root > Bot 旧路径反推 > AppSettings 默认值。
    pub fn effective_workspace_root(&self, bot: Option<&BotProfile>) -> String {
        if let Some(b) = bot {
            let direct = Self::normalize_dir_str(&b.workspace_root);
            if !direct.is_empty() {
                return direct;
            }
            if let Some(inferred) =
                Self::infer_workspace_root_from_paths(&b.orchestrator_workspace, &b.tasks_workspace_root)
            {
                return inferred;
            }
        }
        self.default_workspace_root()
    }

    /// 解析生效的总管会话专属目录（兼容显式历史覆盖；未覆盖时按便携仓派生 `conversations/orchestrator` 或 `conversations/<bot_id>`）。
    pub fn effective_orchestrator_workspace(&self, bot: Option<&BotProfile>) -> String {
        if let Some(b) = bot {
            let explicit = Self::normalize_dir_str(&b.orchestrator_workspace);
            if !explicit.is_empty() {
                return explicit;
            }
            if self.bots.is_empty() {
                let app_explicit = Self::normalize_dir_str(&self.orchestrator_workspace);
                if !app_explicit.is_empty() {
                    return app_explicit;
                }
            }
            let ws_root = self.effective_workspace_root(Some(b));
            if Self::uses_legacy_subpaths_for_root(
                &ws_root,
                Some(b),
                &self.orchestrator_workspace,
                &self.tasks_workspace_root,
            ) {
                return Self::join_subpath(&ws_root, "wecom-orchestrator-hub");
            }
            let vault = crate::vault::VaultPaths::from_root(&ws_root);
            let is_primary = self.is_primary_bot_id(&b.id);
            return vault
                .bot_conversation_dir(Some(&b.id), is_primary)
                .to_string_lossy()
                .to_string();
        }
        let app_explicit = Self::normalize_dir_str(&self.orchestrator_workspace);
        if !app_explicit.is_empty() {
            return app_explicit;
        }
        let ws_root = self.default_workspace_root();
        if Self::uses_legacy_subpaths_for_root(
            &ws_root,
            None,
            &self.orchestrator_workspace,
            &self.tasks_workspace_root,
        ) {
            return Self::join_subpath(&ws_root, "wecom-orchestrator-hub");
        }
        crate::vault::VaultPaths::from_root(&ws_root)
            .orchestrator_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 解析生效的后台任务独立目录根路径（兼容显式历史覆盖；未覆盖时按便携仓派生 `<workspace_root>/tasks`）。
    pub fn effective_tasks_workspace_root(&self, bot: Option<&BotProfile>) -> String {
        if let Some(b) = bot {
            let explicit = Self::normalize_dir_str(&b.tasks_workspace_root);
            if !explicit.is_empty() {
                return explicit;
            }
            if self.bots.is_empty() {
                let app_explicit = Self::normalize_dir_str(&self.tasks_workspace_root);
                if !app_explicit.is_empty() {
                    return app_explicit;
                }
            }
            let ws_root = self.effective_workspace_root(Some(b));
            if Self::uses_legacy_subpaths_for_root(
                &ws_root,
                Some(b),
                &self.orchestrator_workspace,
                &self.tasks_workspace_root,
            ) {
                return Self::join_subpath(&ws_root, "wecom-tasks");
            }
            return crate::vault::VaultPaths::from_root(&ws_root)
                .tasks_dir()
                .to_string_lossy()
                .to_string();
        }
        let app_explicit = Self::normalize_dir_str(&self.tasks_workspace_root);
        if !app_explicit.is_empty() {
            return app_explicit;
        }
        let ws_root = self.default_workspace_root();
        if Self::uses_legacy_subpaths_for_root(
            &ws_root,
            None,
            &self.orchestrator_workspace,
            &self.tasks_workspace_root,
        ) {
            return Self::join_subpath(&ws_root, "wecom-tasks");
        }
        crate::vault::VaultPaths::from_root(&ws_root)
            .tasks_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 解析生效的分身人设与参考资料目录（`<workspace_root>/conversations/personas`）。
    pub fn effective_personas_dir(&self, bot: Option<&BotProfile>) -> String {
        let ws_root = self.effective_workspace_root(bot);
        crate::vault::VaultPaths::from_root(&ws_root)
            .personas_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 解析生效的技能安装主仓目录（便携仓激活时优先使用 `<vault>/skills`，兼容自定义显式路径与旧 `~/.agents/skills`）。
    pub fn effective_skills_install_root(&self) -> String {
        let runtime = crate::vault::resolve_runtime_paths();
        self.effective_skills_install_root_with_vault(runtime.vault())
    }

    /// 显式传入便携仓时的技能安装目录解析（供 `AppState::bootstrap` 与单元测试隔离宿主机指针）。
    pub fn effective_skills_install_root_with_vault(
        &self,
        active_vault: Option<&crate::vault::VaultPaths>,
    ) -> String {
        let explicit = Self::normalize_dir_str(&self.skills_install_root);
        let home = crate::vault::host_home_dir_string();
        let default_legacy = Self::join_subpath(&home, ".agents/skills");
        if let Some(vault) = active_vault {
            if explicit.is_empty() || explicit == default_legacy {
                return vault.skills_dir().to_string_lossy().to_string();
            }
            return explicit;
        }
        if !explicit.is_empty() {
            return explicit;
        }
        let ws_root = self.default_workspace_root();
        crate::vault::VaultPaths::from_root(&ws_root)
            .skills_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 从 `~/.development-skills/config.json` 读取 `repositoriesRoot`（兼容 `repositories_root`）。
    pub fn read_dev_skills_repositories_root(path: &Path) -> Option<String> {
        let raw = std::fs::read_to_string(path).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let repo_root = val
            .get("repositoriesRoot")
            .or_else(|| val.get("repositories_root"))
            .and_then(|v| v.as_str())
            .map(Self::expand_tilde_path)
            .filter(|s| !s.is_empty())?;
        Some(repo_root)
    }

    /// 解析生效的公司仓库根目录：BotProfile > AppSettings > `~/.development-skills/config.json` > `<workspace_root>/code-repos`。
    pub fn effective_repositories_root(&self, bot: Option<&BotProfile>) -> Option<String> {
        self.effective_repositories_root_with_dev_config(
            bot,
            Self::default_dev_skills_config_path().as_deref(),
        )
    }

    pub fn default_repositories_root(&self) -> Option<String> {
        self.default_repositories_root_with_dev_config(
            Self::default_dev_skills_config_path().as_deref(),
        )
    }

    /// 全局默认仓库根目录：仅在无多机器人列表时才回退 legacy `self.repositories_root`，避免被主机器人自定义值污染。
    pub fn default_repositories_root_with_dev_config(
        &self,
        dev_config_path: Option<&Path>,
    ) -> Option<String> {
        if self.bots.is_empty() {
            let app_candidate = Self::expand_tilde_path(&self.repositories_root);
            if !app_candidate.is_empty() {
                return Some(app_candidate);
            }
        }
        if let Some(dev_root) = dev_config_path.and_then(Self::read_dev_skills_repositories_root) {
            return Some(dev_root);
        }
        let ws_root = self.default_workspace_root();
        if !ws_root.is_empty() {
            return Some(
                crate::vault::VaultPaths::from_root(&ws_root)
                    .code_repos_dir()
                    .to_string_lossy()
                    .to_string(),
            );
        }
        None
    }

    pub(super) fn bot_workspace_root_for_repo_derivation(&self, b: &BotProfile) -> Option<String> {
        let direct = Self::normalize_dir_str(&b.workspace_root);
        if !direct.is_empty() {
            return Some(direct);
        }
        if let Some(inferred) =
            Self::infer_workspace_root_from_paths(&b.orchestrator_workspace, &b.tasks_workspace_root)
        {
            return Some(inferred);
        }
        // 当总目录留空且子目录也均未单独定制时，才安全跟随宿主默认总目录；若已使用独立定制子目录则不强行派生。
        if Self::normalize_dir_str(&b.orchestrator_workspace).is_empty()
            && Self::normalize_dir_str(&b.tasks_workspace_root).is_empty()
        {
            return Some(self.default_workspace_root());
        }
        None
    }

    pub fn effective_repositories_root_with_dev_config(
        &self,
        bot: Option<&BotProfile>,
        dev_config_path: Option<&Path>,
    ) -> Option<String> {
        if let Some(b) = bot {
            let candidate = Self::expand_tilde_path(&b.repositories_root);
            if !candidate.is_empty() {
                return Some(candidate);
            }
            if self.bots.is_empty() {
                let app_candidate = Self::expand_tilde_path(&self.repositories_root);
                if !app_candidate.is_empty() {
                    return Some(app_candidate);
                }
            }
            let explicit_ws = Self::normalize_dir_str(&b.workspace_root);
            if let Some(ws) = self.bot_workspace_root_for_repo_derivation(b) {
                let ws_path = Path::new(&ws);
                let is_portable_vault = crate::vault::VaultPaths::is_vault_root(ws_path)
                    || (!explicit_ws.is_empty()
                        && !crate::vault::VaultPaths::is_legacy_workspace_root(ws_path));
                if is_portable_vault {
                    return Some(
                        crate::vault::VaultPaths::from_root(ws_path)
                            .code_repos_dir()
                            .to_string_lossy()
                            .to_string(),
                    );
                }
                if let Some(dev_root) =
                    dev_config_path.and_then(Self::read_dev_skills_repositories_root)
                {
                    return Some(dev_root);
                }
                return Some(
                    crate::vault::VaultPaths::from_root(ws_path)
                        .code_repos_dir()
                        .to_string_lossy()
                        .to_string(),
                );
            }
            if let Some(dev_root) =
                dev_config_path.and_then(Self::read_dev_skills_repositories_root)
            {
                return Some(dev_root);
            }
            return None;
        }
        self.default_repositories_root_with_dev_config(dev_config_path)
    }

}

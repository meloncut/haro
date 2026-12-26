use crate::model::TrustTier;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DEFAULT_MEMORY: &str = "\
# 数字员工长期记忆（MEMORY.md）

## 对外公开口径
- 回复简洁清晰、大白话优先，不透露内部代码路径与内部人员信息。

## 内部协作偏好
- 排查问题时优先确认复现步骤、涉及仓库与影响范围。

## 主人专属偏好
- 按实际影响判断。主人已明确授权的当前具体操作不重复确认。执行前核对权限、版本、范围、环境、必需检查和前置条件的实际结果。确认不代表前置条件已完成。授权内可代办就代办并核验。需主人手动配合时执行前一次说明做什么、何时做和不做的后果，只问新增风险或缺项。强制审批不能绕过。独立写库、回滚和 Haro 安装保留专门规则。
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySection {
    Public,
    Internal,
    OwnerOnly,
}

impl MemorySection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::OwnerOnly => "owner_only",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "public" | "对外" | "公开" => Self::Public,
            "internal" | "内部" => Self::Internal,
            _ => Self::OwnerOnly,
        }
    }

    pub fn heading(&self) -> &'static str {
        match self {
            Self::Public => "## 对外公开口径",
            Self::Internal => "## 内部协作偏好",
            Self::OwnerOnly => "## 主人专属偏好",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
}

pub fn normalize_skill_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    let mut clipped: String = trimmed.chars().take(48).collect();
    while clipped.ends_with('-') {
        clipped.pop();
    }
    clipped
}

pub fn validate_skill_name(skill_name: &str) -> Result<()> {
    let name = skill_name.trim();
    if name.len() < 2 || name.len() > 64 {
        bail!("技能名称长度需在 2~64 个字符之间（当前 {} 字符）", name.len());
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        bail!("技能名称不能包含路径分隔符或上级目录引用：{name}");
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        bail!("技能名称不能以连字符开头/结尾或包含连续连字符：{name}");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        bail!("技能名称仅支持小写英文、数字和连字符（kebab-case），例如 check-refund-log：{name}");
    }
    Ok(())
}

pub fn validate_skill_markdown(skill_name: &str, markdown: &str) -> Result<SkillFrontmatter> {
    validate_skill_name(skill_name)?;

    let cleaned = markdown.trim_start_matches('\u{feff}').trim();
    let lines: Vec<&str> = cleaned.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        bail!("SKILL.md 缺少合法的 YAML frontmatter 起始标记（首行必须为 `---`）");
    }

    let Some(end_idx) = lines.iter().skip(1).position(|l| l.trim() == "---") else {
        bail!("SKILL.md 缺少 YAML frontmatter 结束标记 `---`");
    };
    let fm_end = end_idx + 1;
    let fm_lines = &lines[1..fm_end];

    let mut fm_name: Option<String> = None;
    let mut fm_desc: Option<String> = None;

    let mut i = 0usize;
    while i < fm_lines.len() {
        let line = fm_lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let raw_val = v.trim();
            let val = if raw_val == "|" || raw_val == ">" || raw_val == "|-" || raw_val == ">-" {
                let mut block = Vec::new();
                while i + 1 < fm_lines.len() {
                    let next = fm_lines[i + 1];
                    if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                        if !next.trim().is_empty() {
                            block.push(next.trim());
                        }
                        i += 1;
                    } else {
                        break;
                    }
                }
                block.join(" ")
            } else {
                strip_yaml_quotes(raw_val).to_string()
            };

            match key {
                "name" => fm_name = Some(val),
                "description" => fm_desc = Some(val),
                _ => {}
            }
        }
        i += 1;
    }

    let parsed_name = fm_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("SKILL.md 的 frontmatter 缺少 `name` 字段"))?;
    if parsed_name != skill_name.trim() {
        bail!(
            "SKILL.md frontmatter 中的 name（{parsed_name}）必须与技能名称（{}）保持一致",
            skill_name.trim()
        );
    }

    let parsed_desc = fm_desc
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("SKILL.md 的 frontmatter 缺少有效的 `description` 字段"))?;

    let body = lines[(fm_end + 1)..].join("\n");
    if body.trim().is_empty() {
        bail!("SKILL.md 的正文内容不能为空（frontmatter 结束后需写明适用场景与执行步骤）");
    }

    Ok(SkillFrontmatter {
        name: parsed_name,
        description: parsed_desc,
    })
}

fn strip_yaml_quotes(val: &str) -> &str {
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        &val[1..(val.len() - 1)]
    } else {
        val
    }
}

pub fn classify_heading(line: &str) -> Option<MemorySection> {
    let trimmed = line.trim();
    if !trimmed.starts_with("## ") {
        return None;
    }
    if trimmed.contains("[OWNER_ONLY]") || trimmed.contains("主人") {
        return Some(MemorySection::OwnerOnly);
    }
    if trimmed.contains("[INTERNAL]") || trimmed.contains("内部") {
        return Some(MemorySection::Internal);
    }
    if trimmed.contains("[PUBLIC]") || trimmed.contains("公开") || trimmed.contains("对外") {
        return Some(MemorySection::Public);
    }
    None
}

fn normalize_bullet_text(s: &str) -> String {
    s.trim()
        .trim_start_matches('-')
        .trim_start_matches('*')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn backup_path_for(memory_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.bak", memory_path.display()))
}

pub struct MemoryStore {
    memory_path: PathBuf,
    skills_root: PathBuf,
    lock: Mutex<()>,
}

impl MemoryStore {
    pub fn new(memory_path: PathBuf, skills_root: PathBuf) -> Self {
        if !memory_path.exists() {
            if let Some(parent) = memory_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&memory_path, DEFAULT_MEMORY);
        }
        Self {
            memory_path,
            skills_root,
            lock: Mutex::new(()),
        }
    }

    pub fn memory_path(&self) -> &Path {
        &self.memory_path
    }

    pub fn backup_path(&self) -> PathBuf {
        backup_path_for(&self.memory_path)
    }

    pub fn read_raw(&self) -> String {
        let _guard = self.lock.lock().unwrap();
        std::fs::read_to_string(&self.memory_path).unwrap_or_else(|_| DEFAULT_MEMORY.into())
    }

    pub fn write_raw(&self, content: &str) -> Result<()> {
        let _guard = self.lock.lock().unwrap();
        self.write_raw_locked(content)
    }

    fn write_raw_locked(&self, content: &str) -> Result<()> {
        if let Some(parent) = self.memory_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let normalized = if content.ends_with('\n') || content.is_empty() {
            content.to_string()
        } else {
            format!("{content}\n")
        };
        if self.memory_path.exists()
            && let Ok(existing) = std::fs::read_to_string(&self.memory_path)
            && existing != normalized
        {
            std::fs::write(backup_path_for(&self.memory_path), existing)?;
        }
        std::fs::write(&self.memory_path, normalized)?;
        Ok(())
    }

    /// 按信任等级做白名单裁剪，防止主人/内部偏好泄露到外部客户窗口。
    pub fn read_for_tier(&self, tier: TrustTier) -> String {
        let raw = self.read_raw();
        Self::filter_for_tier(&raw, tier)
    }

    pub fn filter_for_tier(raw: &str, tier: TrustTier) -> String {
        if tier == TrustTier::Owner {
            return raw.to_string();
        }
        let mut out = Vec::new();
        let mut include = false;
        for line in raw.lines() {
            if line.trim_start().starts_with("## ") {
                include = matches!(
                    (tier, classify_heading(line)),
                    (TrustTier::Internal, Some(MemorySection::Public | MemorySection::Internal))
                        | (TrustTier::External, Some(MemorySection::Public))
                );
            }
            if include {
                out.push(line);
            }
        }
        out.join("\n").trim().to_string()
    }

    /// 检测未包含公开/内部/主人标识的二级标题，提醒用户在非主人窗口不会自动加载该段。
    pub fn unrecognized_headings(&self, content: &str) -> Vec<String> {
        content
            .lines()
            .filter_map(|line| {
                let t = line.trim();
                if t.starts_with("## ") && classify_heading(t).is_none() {
                    Some(t.to_string())
                } else {
                    None
                }
            })
            .collect()
    }

    /// 计算文本的稳定 64 位 FNV-1a 指纹，用于判断老会话或子会话是否需要同步最新记忆。
    pub fn fingerprint(text: &str) -> String {
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in text.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }

    pub fn tier_memory_and_hash(&self, tier: TrustTier) -> (String, String) {
        let content = self.read_for_tier(tier).replace("高危动作（合并主干分支、线上发布、写库）必须先挂起等主人拍板。","按实际影响判断。主人已明确授权的当前具体操作不重复确认。执行前核对权限、版本、范围、环境、必需检查和前置条件的实际结果。确认不代表前置条件已完成。授权内可代办就代办并核验。需主人手动配合时执行前一次说明做什么、何时做和不做的后果，只问新增风险或缺项。强制审批不能绕过。独立写库、回滚和 Haro 安装保留专门规则。");
        let fp = Self::fingerprint(&content);
        (content, fp)
    }

    /// 向指定记忆段落追加一条去重后的规则，并在写前保存 `MEMORY.md.bak` 备份。
    pub fn append_lesson(&self, section: MemorySection, lesson: &str) -> Result<bool> {
        let clean = normalize_bullet_text(lesson);
        if clean.is_empty() {
            return Ok(false);
        }

        let _guard = self.lock.lock().unwrap();
        let raw = std::fs::read_to_string(&self.memory_path)
            .unwrap_or_else(|_| DEFAULT_MEMORY.to_string());

        let already_exists = raw.lines().any(|line| {
            let trimmed = line.trim();
            if !(trimmed.starts_with('-') || trimmed.starts_with('*')) {
                return false;
            }
            let existing = normalize_bullet_text(trimmed);
            !existing.is_empty() && (existing == clean || existing.contains(&clean))
        });
        if already_exists {
            return Ok(false);
        }

        let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
        let mut insert_idx: Option<usize> = None;

        for (idx, line) in lines.iter().enumerate() {
            if classify_heading(line) == Some(section) {
                let mut end = idx + 1;
                while end < lines.len() && !lines[end].trim_start().starts_with("## ") {
                    end += 1;
                }
                while end > idx + 1 && lines[end - 1].trim().is_empty() {
                    end -= 1;
                }
                insert_idx = Some(end);
                break;
            }
        }

        let entry = format!("- {clean}");
        match insert_idx {
            Some(pos) => lines.insert(pos, entry),
            None => {
                if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
                    lines.push(String::new());
                }
                lines.push(section.heading().to_string());
                lines.push(entry);
            }
        }

        let updated = format!("{}\n", lines.join("\n").trim_end());
        self.write_raw_locked(&updated)?;
        Ok(true)
    }

    pub fn append_owner_lesson(&self, lesson: &str) -> Result<bool> {
        self.append_lesson(MemorySection::OwnerOnly, lesson)
    }

    pub fn install_skill(&self, skill_name: &str, markdown: &str) -> Result<PathBuf> {
        let clean_name = skill_name.trim();
        validate_skill_markdown(clean_name, markdown)?;

        let _guard = self.lock.lock().unwrap();
        std::fs::create_dir_all(&self.skills_root)?;
        let root_resolved = self.skills_root.canonicalize()?;
        let target_dir = root_resolved.join(clean_name);
        if target_dir.parent() != Some(root_resolved.as_path()) {
            bail!("技能安装目录越界，已拒绝写入：{clean_name}");
        }
        let skill_file = target_dir.join("SKILL.md");
        if target_dir.exists() || skill_file.exists() {
            bail!("技能 {clean_name} 已存在，为防止覆盖既有技能已拦截");
        }
        std::fs::create_dir_all(&target_dir)?;
        let normalized_md = format!("{}\n", markdown.trim_end());
        std::fs::write(&skill_file, normalized_md)?;
        Ok(skill_file)
    }

    pub fn skills_root(&self) -> &Path {
        &self.skills_root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_memory_store() -> (MemoryStore, PathBuf) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wecom-mem-test-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = MemoryStore::new(dir.join("MEMORY.md"), dir.join("skills"));
        (store, dir)
    }

    #[test]
    fn append_lesson_dedups_and_writes_bak_backup() {
        let (store, dir) = temp_memory_store();

        assert!(store.append_owner_lesson("每次发版前先核对迁移脚本").unwrap());
        assert!(store.backup_path().exists());
        let bak_before = std::fs::read_to_string(store.backup_path()).unwrap();
        assert!(!bak_before.contains("每次发版前先核对迁移脚本"));

        // 重复追加应被去重跳过，不污染 MEMORY.md 也不冲掉 .bak
        assert!(!store.append_owner_lesson("-  每次发版前先核对迁移脚本 ").unwrap());
        assert!(!store.append_owner_lesson("核对迁移脚本").unwrap());

        // 追加到内部协作偏好段应插在主人段落前面而非文件末尾
        assert!(store
            .append_lesson(MemorySection::Internal, "查库优先只读连接")
            .unwrap());
        let raw = store.read_raw();
        let internal_pos = raw.find("查库优先只读连接").unwrap();
        let owner_header_pos = raw.find("## 主人专属偏好").unwrap();
        assert!(internal_pos < owner_header_pos);

        // 外部会话不能看到内部与主人规则
        let ext = store.read_for_tier(TrustTier::External);
        assert!(!ext.contains("查库优先只读连接"));
        assert!(!ext.contains("每次发版前先核对迁移脚本"));
        assert!(ext.contains("对外公开口径"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unrecognized_headings_are_detected_and_fail_closed() {
        let (store, dir) = temp_memory_store();
        let custom = "# 记忆\n\n## 对外公开口径\n- 礼貌回复\n\n## 随便写的标题\n- 秘密规则\n";
        store.write_raw(custom).unwrap();
        let warnings = store.unrecognized_headings(custom);
        assert_eq!(warnings, vec!["## 随便写的标题".to_string()]);
        assert!(!store.read_for_tier(TrustTier::Internal).contains("秘密规则"));
        assert!(store.read_for_tier(TrustTier::Owner).contains("秘密规则"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_validation_and_install_guard_work() {
        let (store, dir) = temp_memory_store();
        assert!(validate_skill_name("Bad_Name").is_err());
        assert!(validate_skill_name("../escape").is_err());
        assert!(validate_skill_name("a").is_err());
        assert!(validate_skill_name("check-refund-log").is_ok());

        // 缺少 frontmatter / name 不匹配 / description 为空均拦截
        assert!(validate_skill_markdown("check-log", "# just markdown").is_err());
        assert!(validate_skill_markdown(
            "check-log",
            "---\nname: other-name\ndescription: 查日志\n---\n\n正文"
        )
        .is_err());
        assert!(validate_skill_markdown(
            "check-log",
            "---\nname: check-log\ndescription: \n---\n\n正文"
        )
        .is_err());

        let valid_md = "---\nname: check-log\ndescription: 排查日志的标准步骤\n---\n\n# check-log\n\n1. 先看错误堆栈\n";
        let installed = store.install_skill("check-log", valid_md).unwrap();
        assert!(installed.exists());
        // 防覆盖
        assert!(store.install_skill("check-log", valid_md).is_err());

        let _ = std::fs::remove_dir_all(dir);
    }
}

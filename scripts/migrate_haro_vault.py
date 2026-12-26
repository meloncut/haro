#!/usr/bin/env python3
"""Backup-first idempotent migration and verification tool for Haro's unified portable vault.

Supports:
  --plan    Inspect source/target state and print the exact migration plan without modifying files.
  --apply   Verify safety guards, snapshot backups, migrate into the 8-item vault layout,
            rewrite state.db & git worktree pointers, sync skills symlinks, align configs, and verify.
  --verify  Audit vault layout, SQLite integrity & rewritten paths, worktrees, symlinks, and pointers.
"""

from __future__ import annotations

import argparse
import dataclasses
from datetime import datetime
import fcntl
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import uuid
from typing import Any

VAULT_MANIFEST_FILENAME = ".haro-vault.json"
DEFAULT_VAULT_REL_LAYOUT = {
    "data": "data",
    "conversations": "conversations",
    "orchestrator": "conversations/orchestrator",
    "personas": "conversations/personas",
    "tasks": "tasks",
    "code_repos": "code-repos",
    "skills": "skills",
    "credentials": "credentials",
    "ssh": "credentials/ssh",
    "cache": "cache",
}
ENGINE_SKILLS_REL_DIRS = (
    ".agents/skills",
    ".gemini/config/skills",
    ".claude/skills",
    ".codex/skills",
)
RUNTIME_TRANSIENT_FILES = {
    "haro.lock",
    "haro.sock",
    "haro-mcp.sock",
    "haro-restart.lock",
    "last-restart.log",
    "state.db",
    "state.db-wal",
    "state.db-shm",
}
SECRET_KEYS = ("secret", "corp_secret", "app_secret", "client_secret")


@dataclasses.dataclass(frozen=True)
class MigrationPaths:
    home: Path
    vault_root: Path
    legacy_data_dir: Path
    legacy_workspace_dir: Path
    legacy_code_repos: Path
    legacy_skills_dir: Path
    dev_skills_config: Path
    antigravity_projects_dir: Path
    sidecar_run_sh: Path
    pointer_file: Path
    backup_dir: Path

    @property
    def legacy_orch_dir(self) -> Path:
        return self.legacy_workspace_dir / "wecom-orchestrator-hub"

    @property
    def legacy_tasks_dir(self) -> Path:
        return self.legacy_workspace_dir / "wecom-tasks"

    @property
    def vault_data_dir(self) -> Path:
        return self.vault_root / "data"

    @property
    def vault_orch_dir(self) -> Path:
        return self.vault_root / "conversations/orchestrator"

    @property
    def vault_personas_dir(self) -> Path:
        return self.vault_root / "conversations/personas"

    @property
    def vault_tasks_dir(self) -> Path:
        return self.vault_root / "tasks"

    @property
    def vault_code_repos_dir(self) -> Path:
        return self.vault_root / "code-repos"

    @property
    def vault_skills_dir(self) -> Path:
        return self.vault_root / "skills"

    @property
    def vault_credentials_dir(self) -> Path:
        return self.vault_root / "credentials"

    @property
    def vault_ssh_dir(self) -> Path:
        return self.vault_root / "credentials/ssh"

    @property
    def vault_cache_dir(self) -> Path:
        return self.vault_root / "cache"


def expand_tilde(raw: str, home: Path) -> Path:
    s = raw.strip()
    if s == "~":
        return home
    if s.startswith("~/"):
        return home / s[2:]
    return Path(s)


def _norm_str(path: Path) -> str:
    s = str(path)
    return s.rstrip("/") if len(s) > 1 else s


def is_same_resolved_path(a: Path, b: Path) -> bool:
    try:
        return a.resolve() == b.resolve()
    except OSError:
        return _norm_str(a) == _norm_str(b)


def write_atomic_text(path: Path, text: str, mode: int | None = None) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
        if mode is not None:
            os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    finally:
        if tmp_path.exists():
            try:
                tmp_path.unlink()
            except OSError:
                pass


def build_path_mappings(paths: MigrationPaths) -> list[tuple[str, str]]:
    """Build longest-first prefix rewrite rules from legacy paths to portable vault paths."""
    raw_pairs = [
        (paths.legacy_tasks_dir, paths.vault_tasks_dir),
        (paths.legacy_orch_dir, paths.vault_orch_dir),
        (paths.legacy_code_repos, paths.vault_code_repos_dir),
        (paths.legacy_skills_dir, paths.vault_skills_dir),
        (paths.legacy_data_dir / "MEMORY.md", paths.vault_data_dir / "MEMORY.md"),
        (paths.legacy_data_dir, paths.vault_data_dir),
    ]
    expanded_pairs: list[tuple[str, str]] = []
    for src_path, dst_path in raw_pairs:
        dst_str = _norm_str(dst_path)
        src_variants = {_norm_str(src_path)}
        if not is_same_resolved_path(src_path, dst_path):
            try:
                src_variants.add(_norm_str(src_path.resolve()))
            except OSError:
                pass
        for src_str in src_variants:
            if src_str and dst_str and not is_same_resolved_path(Path(src_str), dst_path):
                expanded_pairs.append((src_str, dst_str))

    dedup: list[tuple[str, str]] = []
    seen_src: set[str] = set()
    for src, dst in sorted(expanded_pairs, key=lambda item: len(item[0]), reverse=True):
        if src not in seen_src:
            seen_src.add(src)
            dedup.append((src, dst))
    return dedup


def rewrite_prefixed_path(raw: str, mappings: list[tuple[str, str]], home: Path) -> str:
    if not raw or not isinstance(raw, str):
        return raw
    trimmed = raw.strip()
    if not trimmed:
        return raw
    expanded = _norm_str(expand_tilde(trimmed, home)) if trimmed.startswith("~") else trimmed.rstrip("/")
    if not expanded:
        return raw
    for src, dst in mappings:
        if expanded == src:
            return dst
        prefix = f"{src}/"
        if expanded.startswith(prefix):
            return f"{dst}/{expanded[len(prefix):]}"
    return raw


def check_live_safety(paths: MigrationPaths) -> list[str]:
    """Return blocking issues if Haro or any active queued/running task is still active."""
    blockers: list[str] = []
    for lock_file in (
        paths.legacy_data_dir / "haro.lock",
        paths.legacy_data_dir / "haro-restart.lock",
        paths.vault_cache_dir / "haro.lock",
        paths.vault_cache_dir / "haro-restart.lock",
    ):
        if lock_file.is_file():
            try:
                with open(lock_file, "a+b") as fh:
                    try:
                        fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                        fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
                    except BlockingIOError:
                        blockers.append(f"运行锁仍在占用: {lock_file}")
            except OSError:
                pass

    db_file = paths.legacy_data_dir / "state.db"
    if db_file.is_file():
        try:
            conn = sqlite3.connect(f"file:{db_file}?mode=ro", uri=True)
            rows = conn.execute(
                "SELECT short_id, task_id, status, title FROM tasks "
                "WHERE status IN ('queued', 'running', 'waiting_approval')"
            ).fetchall()
            conn.close()
            for short_id, task_id, status, title in rows:
                tag = f"#{short_id}" if short_id else task_id
                blockers.append(f"存在活跃任务 {tag} ({task_id}, {status}): {title}")
        except sqlite3.Error as exc:
            blockers.append(f"无法读取现有状态库进行安全核对 ({db_file}): {exc}")

    return blockers


def sqlite_online_backup(src_db: Path, dst_db: Path) -> None:
    """Safely copy an active WAL SQLite DB to dst_db and checkpoint WAL cleanly."""
    dst_db.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{dst_db.name}.", suffix=".tmp", dir=str(dst_db.parent))
    os.close(fd)
    tmp_db = Path(tmp_name)
    try:
        src_conn = sqlite3.connect(f"file:{src_db}?mode=ro", uri=True)
        dst_conn = sqlite3.connect(str(tmp_db))
        try:
            src_conn.backup(dst_conn)
            dst_conn.commit()
            dst_conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        finally:
            dst_conn.close()
            src_conn.close()
        os.replace(tmp_db, dst_db)
        for suffix in ("-wal", "-shm"):
            stale_side = Path(f"{dst_db}{suffix}")
            if stale_side.exists():
                stale_side.unlink()
    finally:
        if tmp_db.exists():
            try:
                tmp_db.unlink()
            except OSError:
                pass


def create_pre_migration_backup(paths: MigrationPaths) -> dict[str, Any]:
    """Create a snapshot backup of DB, memory, and host configs prior to modifying anything."""
    paths.backup_dir.mkdir(parents=True, exist_ok=True)
    backed_up: list[str] = []

    legacy_db = paths.legacy_data_dir / "state.db"
    if legacy_db.is_file():
        sqlite_online_backup(legacy_db, paths.backup_dir / "state.db")
        backed_up.append("state.db")

    for fname in ("MEMORY.md", "MEMORY.md.bak", "vault-pointer.json", "last-restart.log"):
        src = paths.legacy_data_dir / fname
        if src.is_file():
            shutil.copy2(src, paths.backup_dir / fname)
            backed_up.append(fname)

    for label, src_file in (
        ("dev-skills-config.json", paths.dev_skills_config),
        ("vault-pointer-xdg.json", paths.pointer_file),
        ("sidecar-run.sh", paths.sidecar_run_sh),
    ):
        if src_file.is_file():
            shutil.copy2(src_file, paths.backup_dir / label)
            backed_up.append(label)

    if paths.antigravity_projects_dir.is_dir():
        proj_bak = paths.backup_dir / "antigravity-projects"
        proj_bak.mkdir(parents=True, exist_ok=True)
        for jf in sorted(paths.antigravity_projects_dir.glob("*.json")):
            shutil.copy2(jf, proj_bak / jf.name)
            backed_up.append(f"antigravity-projects/{jf.name}")

    return {"backup_dir": str(paths.backup_dir), "items": backed_up}


def ensure_vault_layout(paths: MigrationPaths) -> Path:
    """Create the 8-item portable vault structure and write .haro-vault.json if absent."""
    for directory in (
        paths.vault_root,
        paths.vault_data_dir,
        paths.vault_data_dir / "backups",
        paths.vault_root / "conversations",
        paths.vault_orch_dir,
        paths.vault_personas_dir,
        paths.vault_tasks_dir,
        paths.vault_code_repos_dir,
        paths.vault_skills_dir,
        paths.vault_credentials_dir,
        paths.vault_ssh_dir,
        paths.vault_cache_dir,
    ):
        directory.mkdir(parents=True, exist_ok=True)

    os.chmod(paths.vault_credentials_dir, 0o700)
    os.chmod(paths.vault_ssh_dir, 0o700)

    manifest_path = paths.vault_root / VAULT_MANIFEST_FILENAME
    if not manifest_path.is_file():
        manifest = {
            "version": 1,
            "vault_id": f"haro-vault-{uuid.uuid4().hex[:12]}",
            "created_at": int(datetime.now().timestamp() * 1000),
            "layout": DEFAULT_VAULT_REL_LAYOUT,
        }
        write_atomic_text(manifest_path, json.dumps(manifest, indent=2, ensure_ascii=False) + "\n")
    return manifest_path


def _copy_tree_contents(src: Path, dst: Path) -> int:
    """Copy missing files from src into dst preserving symlinks, without clobbering repaired vault files."""
    if not src.is_dir() or is_same_resolved_path(src, dst):
        return 0
    dst.mkdir(parents=True, exist_ok=True)
    if shutil.which("rsync"):
        proc = subprocess.run(
            [
                "rsync",
                "-a",
                "--links",
                "--ignore-existing",
                f"{_norm_str(src)}/",
                f"{_norm_str(dst)}/",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0:
            return sum(1 for _ in dst.iterdir())
    for dirpath, dirnames, filenames in os.walk(src, followlinks=False):
        rel = Path(dirpath).relative_to(src)
        target_dir = dst / rel
        target_dir.mkdir(parents=True, exist_ok=True)
        for d in list(dirnames):
            s_dir = Path(dirpath) / d
            t_dir = target_dir / d
            if s_dir.is_symlink():
                if not t_dir.exists() and not t_dir.is_symlink():
                    t_dir.symlink_to(os.readlink(s_dir))
                dirnames.remove(d)
        for fname in filenames:
            s_file = Path(dirpath) / fname
            t_file = target_dir / fname
            if t_file.exists() or t_file.is_symlink():
                continue
            if s_file.is_symlink():
                t_file.symlink_to(os.readlink(s_file))
            else:
                shutil.copy2(s_file, t_file)
    return sum(1 for _ in dst.iterdir())


def copy_legacy_data_files(paths: MigrationPaths, *, refresh_db: bool = False) -> dict[str, Any]:
    copied: list[str] = []
    if paths.legacy_data_dir.is_dir() and not is_same_resolved_path(paths.legacy_data_dir, paths.vault_data_dir):
        for fname in ("MEMORY.md", "MEMORY.md.bak"):
            src = paths.legacy_data_dir / fname
            dst = paths.vault_data_dir / fname
            if src.is_file() and not dst.exists():
                shutil.copy2(src, dst)
                copied.append(fname)

        legacy_backups = paths.legacy_data_dir / "backups"
        if legacy_backups.is_dir():
            for item in sorted(legacy_backups.iterdir()):
                if item.name.startswith("pre-vault-migration-"):
                    continue
                target = paths.vault_data_dir / "backups" / item.name
                if target.exists():
                    continue
                if item.is_dir():
                    shutil.copytree(item, target, symlinks=True)
                elif item.is_file():
                    shutil.copy2(item, target)
                copied.append(f"backups/{item.name}")

        restart_log = paths.legacy_data_dir / "last-restart.log"
        dst_log = paths.vault_cache_dir / "last-restart.log"
        if restart_log.is_file() and not dst_log.exists():
            shutil.copy2(restart_log, dst_log)
            copied.append("cache/last-restart.log")

    vault_db = paths.vault_data_dir / "state.db"
    legacy_db = paths.legacy_data_dir / "state.db"
    db_copied = False
    if legacy_db.is_file() and (refresh_db or not vault_db.exists()):
        sqlite_online_backup(legacy_db, vault_db)
        db_copied = True
        copied.append("data/state.db")

    return {"copied": copied, "db_copied": db_copied}


def redact_settings_for_config_json(settings: dict[str, Any], paths: MigrationPaths) -> dict[str, Any]:
    redacted = json.loads(json.dumps(settings))
    channels = redacted.get("channels")
    if isinstance(channels, dict):
        for ch_val in channels.values():
            if isinstance(ch_val, dict):
                for key in SECRET_KEYS:
                    if key in ch_val:
                        ch_val[key] = ""
    bots = redacted.get("bots")
    if isinstance(bots, list):
        for bot in bots:
            if isinstance(bot, dict) and "secret" in bot:
                bot["secret"] = ""

    return {
        "version": 1,
        "vault_root": str(paths.vault_root),
        "layout": DEFAULT_VAULT_REL_LAYOUT,
        "effective_paths": {
            "data": str(paths.vault_data_dir),
            "orchestrator": str(paths.vault_orch_dir),
            "personas": str(paths.vault_personas_dir),
            "tasks": str(paths.vault_tasks_dir),
            "code_repos": str(paths.vault_code_repos_dir),
            "skills": str(paths.vault_skills_dir),
            "ssh": str(paths.vault_ssh_dir),
            "cache": str(paths.vault_cache_dir),
        },
        "settings": redacted,
    }


def _sanitize_bot_dir_segment(bot_id: str) -> str:
    cleaned = []
    for ch in (bot_id or "").strip():
        cleaned.append(ch if (ch.isalnum() and ch.isascii()) or ch in "-_" else "-")
    res = "".join(cleaned).strip("-")
    if not res or res in (".", ".."):
        return "orchestrator"
    return res


def _primary_bot_index(bots: list[Any]) -> int | None:
    """Match Rust AppSettings::primary_bot_profile selection priority."""
    for idx, bot in enumerate(bots):
        if isinstance(bot, dict) and bot.get("channel") == "wecom" and bot.get("enabled"):
            return idx
    for idx, bot in enumerate(bots):
        if isinstance(bot, dict) and bot.get("channel") == "wecom":
            return idx
    return 0 if bots else None


def _rewrite_settings_json_for_vault(
    raw_json: str,
    paths: MigrationPaths,
    mappings: list[tuple[str, str]],
) -> tuple[dict[str, Any], bool]:
    settings = json.loads(raw_json)
    changed = False

    def _clean_legacy_subpath(cur: str, vault_derived: str) -> str:
        norm_cur = _norm_str(expand_tilde(cur, paths.home)) if cur else ""
        if not norm_cur:
            return ""
        rewritten = rewrite_prefixed_path(norm_cur, mappings, paths.home)
        if rewritten == vault_derived or _norm_str(Path(norm_cur)) == vault_derived:
            return ""
        return rewritten

    if settings.get("workspace_root") != str(paths.vault_root):
        settings["workspace_root"] = str(paths.vault_root)
        changed = True

    for field, derived in (
        ("orchestrator_workspace", str(paths.vault_orch_dir)),
        ("tasks_workspace_root", str(paths.vault_tasks_dir)),
        ("repositories_root", str(paths.vault_code_repos_dir)),
    ):
        old_val = str(settings.get(field) or "")
        new_val = _clean_legacy_subpath(old_val, derived)
        if new_val != old_val:
            settings[field] = new_val
            changed = True

    # Store empty skills_install_root so moving the portable vault directory elsewhere derives <new_vault>/skills automatically
    old_skills_root = str(settings.get("skills_install_root") or "")
    legacy_skills_norm = _norm_str(paths.legacy_skills_dir)
    if old_skills_root in (legacy_skills_norm, str(paths.vault_skills_dir), "~/.agents/skills"):
        if old_skills_root != "":
            settings["skills_install_root"] = ""
            changed = True

    bots = settings.get("bots")
    if isinstance(bots, list):
        primary_idx = _primary_bot_index(bots)
        for idx, bot in enumerate(bots):
            if not isinstance(bot, dict):
                continue
            if bot.get("workspace_root") != str(paths.vault_root):
                bot["workspace_root"] = str(paths.vault_root)
                changed = True
            bot_id = str(bot.get("id") or "").strip()
            is_primary = idx == primary_idx
            seg = _sanitize_bot_dir_segment(bot_id)
            if not is_primary and seg in ("orchestrator", "personas"):
                seg = f"bot-{seg}"
            expected_orch = (
                str(paths.vault_orch_dir)
                if is_primary
                else str(paths.vault_root / "conversations" / seg)
            )
            for field, derived in (
                ("orchestrator_workspace", expected_orch),
                ("tasks_workspace_root", str(paths.vault_tasks_dir)),
                ("repositories_root", str(paths.vault_code_repos_dir)),
            ):
                old_val = str(bot.get(field) or "")
                new_val = _clean_legacy_subpath(old_val, derived)
                if new_val != old_val:
                    bot[field] = new_val
                    changed = True

    return settings, changed


def rewrite_vault_sqlite_paths(
    paths: MigrationPaths,
    mappings: list[tuple[str, str]],
) -> dict[str, Any]:
    """Update structured path columns in `<vault>/data/state.db` and export `data/config.json`."""
    db_path = paths.vault_data_dir / "state.db"
    stats = {
        "tasks_updated": 0,
        "resources_updated": 0,
        "resources_deduped": 0,
        "skills_updated": 0,
        "settings_updated": False,
        "config_json_written": False,
    }
    if not db_path.is_file():
        return stats

    conn = sqlite3.connect(str(db_path))
    try:
        conn.execute("PRAGMA foreign_keys=ON")
        # 1. tasks.workspace_path
        for task_id, ws in conn.execute("SELECT task_id, workspace_path FROM tasks").fetchall():
            new_ws = rewrite_prefixed_path(ws, mappings, paths.home)
            if new_ws != ws:
                conn.execute(
                    "UPDATE tasks SET workspace_path = ? WHERE task_id = ?",
                    (new_ws, task_id),
                )
                stats["tasks_updated"] += 1

        # 2. epic_resources.locator (+ repo_root)
        repo_prefix = f"{_norm_str(paths.vault_code_repos_dir)}/"
        res_rows = conn.execute(
            "SELECT resource_id, epic_id, kind, locator, repo_root FROM epic_resources"
        ).fetchall()
        for res_id, epic_id, kind, locator, repo_root in res_rows:
            new_loc = rewrite_prefixed_path(locator, mappings, paths.home)
            new_repo_root = (
                rewrite_prefixed_path(repo_root, mappings, paths.home)
                if repo_root
                else repo_root
            )
            if not new_repo_root and new_loc.startswith(repo_prefix):
                rel = new_loc[len(repo_prefix):].split("/", 1)[0]
                if rel:
                    new_repo_root = f"{repo_prefix}{rel}"
            if new_loc != locator or new_repo_root != repo_root:
                clash = None
                if new_loc != locator:
                    clash = conn.execute(
                        "SELECT resource_id FROM epic_resources WHERE epic_id = ? AND kind = ? AND locator = ? AND resource_id != ?",
                        (epic_id, kind, new_loc, res_id),
                    ).fetchone()
                if clash:
                    conn.execute("DELETE FROM epic_resources WHERE resource_id = ?", (res_id,))
                    stats["resources_deduped"] += 1
                else:
                    conn.execute(
                        "UPDATE epic_resources SET locator = ?, repo_root = ? WHERE resource_id = ?",
                        (new_loc, new_repo_root, res_id),
                    )
                    stats["resources_updated"] += 1

        # 3. skill_candidates.installed_path
        has_sc = conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='skill_candidates'"
        ).fetchone()
        if has_sc:
            for cid, inst in conn.execute(
                "SELECT candidate_id, installed_path FROM skill_candidates WHERE installed_path IS NOT NULL AND installed_path != ''"
            ).fetchall():
                new_inst = rewrite_prefixed_path(inst, mappings, paths.home)
                if new_inst != inst:
                    conn.execute(
                        "UPDATE skill_candidates SET installed_path = ? WHERE candidate_id = ?",
                        (new_inst, cid),
                    )
                    stats["skills_updated"] += 1

        # 4. settings.app_settings
        row = conn.execute("SELECT value FROM settings WHERE key = 'app_settings'").fetchone()
        if row:
            updated_settings, changed = _rewrite_settings_json_for_vault(row[0], paths, mappings)
            if changed:
                conn.execute(
                    "UPDATE settings SET value = ? WHERE key = 'app_settings'",
                    (json.dumps(updated_settings, ensure_ascii=False),),
                )
                stats["settings_updated"] = True
            cfg_snapshot = redact_settings_for_config_json(updated_settings, paths)
            write_atomic_text(
                paths.vault_data_dir / "config.json",
                json.dumps(cfg_snapshot, indent=2, ensure_ascii=False) + "\n",
                mode=0o600,
            )
            stats["config_json_written"] = True

        conn.commit()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    finally:
        conn.close()

    return stats


def _rewrite_gitdir_file(file_path: Path, mappings: list[tuple[str, str]], home: Path, *, prefix: str = "") -> bool:
    try:
        raw = file_path.read_text(encoding="utf-8")
    except OSError:
        return False
    stripped = raw.strip()
    if prefix:
        if not stripped.startswith(prefix):
            return False
        target = stripped[len(prefix):].strip()
        new_target = rewrite_prefixed_path(target, mappings, home)
        if new_target != target:
            file_path.write_text(f"{prefix}{new_target}\n", encoding="utf-8")
            return True
        return False
    new_target = rewrite_prefixed_path(stripped, mappings, home)
    if new_target != stripped:
        file_path.write_text(f"{new_target}\n", encoding="utf-8")
        return True
    return False


def repair_git_worktrees(paths: MigrationPaths, mappings: list[tuple[str, str]]) -> dict[str, Any]:
    """Repair bidirectional pointers between linked `.git` files and `.git/worktrees/<name>/gitdir`."""
    repaired_dot_git = 0
    repaired_backrefs = 0
    checked_worktrees: list[str] = []

    scan_roots = [
        paths.vault_tasks_dir,
        paths.vault_code_repos_dir,
        paths.vault_orch_dir,
    ]
    for root in scan_roots:
        if not root.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(root):
            # Avoid walking into deep build artifacts/deps
            dirnames[:] = [d for d in dirnames if d not in ("target", "node_modules", ".git")]
            dot_git = Path(dirpath) / ".git"
            if dot_git.is_file():
                if _rewrite_gitdir_file(dot_git, mappings, paths.home, prefix="gitdir: "):
                    repaired_dot_git += 1
                checked_worktrees.append(dirpath)

            git_dir = Path(dirpath) / ".git"
            wt_meta_root = git_dir / "worktrees"
            if wt_meta_root.is_dir():
                for wt_entry in wt_meta_root.iterdir():
                    back_file = wt_entry / "gitdir"
                    if back_file.is_file() and _rewrite_gitdir_file(back_file, mappings, paths.home):
                        repaired_backrefs += 1

    return {
        "repaired_dot_git_files": repaired_dot_git,
        "repaired_worktree_backrefs": repaired_backrefs,
        "worktree_count": len(checked_worktrees),
        "worktrees": checked_worktrees,
    }


def _rewrite_symlink_if_needed(link_path: Path, mappings: list[tuple[str, str]], home: Path) -> bool:
    if not link_path.is_symlink():
        return False
    raw_target = os.readlink(link_path)
    p = Path(raw_target)
    if not p.is_absolute():
        abs_target = _norm_str(Path(os.path.normpath(str(link_path.parent / p))))
    else:
        abs_target = _norm_str(p)
    new_target = rewrite_prefixed_path(abs_target, mappings, home)
    if new_target != abs_target and Path(new_target).exists():
        link_path.unlink()
        link_path.symlink_to(new_target)
        return True
    return False


def sync_skills_and_links(paths: MigrationPaths, mappings: list[tuple[str, str]]) -> dict[str, Any]:
    """Migrate owned skills to `<vault>/skills/` and maintain symlinks for all AI engines."""
    copied_skills: list[str] = []
    linked_count = 0
    repaired_links = 0

    if paths.legacy_skills_dir.is_dir() and not is_same_resolved_path(paths.legacy_skills_dir, paths.vault_skills_dir):
        for item in sorted(paths.legacy_skills_dir.iterdir()):
            if item.name.startswith("."):
                continue
            if item.is_symlink():
                continue
            if item.is_dir():
                dst = paths.vault_skills_dir / item.name
                if not dst.exists():
                    shutil.copytree(item, dst, symlinks=True)
                    copied_skills.append(item.name)

    vault_skill_dirs = sorted(
        d for d in paths.vault_skills_dir.iterdir()
        if d.is_dir() and not d.name.startswith(".")
    )

    for rel_dir in ENGINE_SKILLS_REL_DIRS:
        eng_dir = paths.home / rel_dir
        if not eng_dir.exists() and not eng_dir.is_symlink():
            continue
        if eng_dir.is_dir():
            for existing in list(eng_dir.iterdir()):
                if _rewrite_symlink_if_needed(existing, mappings, paths.home):
                    repaired_links += 1

        if is_same_resolved_path(eng_dir, paths.legacy_skills_dir):
            # Replace legacy dir with symlink? No: maintain individual symlinks inside existing dirs,
            # or if legacy dir only contains migrated skills link missing ones cleanly without deleting unknown dirs.
            for skill_dir in vault_skill_dirs:
                target_entry = eng_dir / skill_dir.name
                if target_entry.is_symlink():
                    if Path(os.readlink(target_entry)) != skill_dir:
                        target_entry.unlink()
                        target_entry.symlink_to(skill_dir)
                        linked_count += 1
                elif not target_entry.exists():
                    target_entry.symlink_to(skill_dir)
                    linked_count += 1
        elif eng_dir.is_dir():
            for skill_dir in vault_skill_dirs:
                target_entry = eng_dir / skill_dir.name
                if not target_entry.exists() and not target_entry.is_symlink():
                    target_entry.symlink_to(skill_dir)
                    linked_count += 1

    return {
        "copied_skills": copied_skills,
        "linked_skills": linked_count,
        "repaired_symlinks": repaired_links,
    }


def align_external_configs(
    paths: MigrationPaths,
    mappings: list[tuple[str, str]],
    *,
    activate_pointer: bool = True,
) -> dict[str, Any]:
    aligned: list[str] = []

    # 1. ~/.development-skills/config.json
    if paths.dev_skills_config.is_file():
        try:
            dev_cfg = json.loads(paths.dev_skills_config.read_text(encoding="utf-8"))
            if isinstance(dev_cfg, dict):
                key = "repositoriesRoot" if "repositoriesRoot" in dev_cfg else "repositories_root"
                new_val = str(paths.vault_code_repos_dir)
                if dev_cfg.get(key) != new_val:
                    dev_cfg[key] = new_val
                    write_atomic_text(
                        paths.dev_skills_config,
                        json.dumps(dev_cfg, indent=2, ensure_ascii=False) + "\n",
                    )
                    aligned.append("dev-skills-config")
        except (OSError, json.JSONDecodeError):
            pass

    # 2. ~/.gemini/config/projects/*.json
    if paths.antigravity_projects_dir.is_dir():
        for pf in sorted(paths.antigravity_projects_dir.glob("*.json")):
            try:
                raw_text = pf.read_text(encoding="utf-8")
                obj = json.loads(raw_text)
                resources = (obj.get("projectResources") or {}).get("resources")
                if not isinstance(resources, list):
                    continue
                proj_changed = False
                for res in resources:
                    if not isinstance(res, dict):
                        continue
                    for rkey in ("folderUri", "uri", "path"):
                        val = res.get(rkey)
                        if not isinstance(val, str) or not val:
                            continue
                        if val.startswith("file://"):
                            inner = val[len("file://"):]
                            new_inner = rewrite_prefixed_path(inner, mappings, paths.home)
                            if new_inner != inner:
                                res[rkey] = f"file://{new_inner}"
                                proj_changed = True
                        else:
                            new_val = rewrite_prefixed_path(val, mappings, paths.home)
                            if new_val != val:
                                res[rkey] = new_val
                                proj_changed = True
                if proj_changed:
                    write_atomic_text(pf, json.dumps(obj, indent=2, ensure_ascii=False) + "\n")
                    aligned.append(f"project:{pf.name}")
            except (OSError, json.JSONDecodeError):
                pass

    # 3. sidecar run.sh (note: RESTART_LOCK resides in vault cache/, NOT data/)
    if paths.sidecar_run_sh.is_file():
        orig = paths.sidecar_run_sh.read_text(encoding="utf-8")
        updated = orig
        for token in ("${HOME}/.wecom-digital-employee-rs", str(paths.legacy_data_dir)):
            updated = updated.replace(f'DATA_DIR="{token}"', f'DATA_DIR="{paths.vault_data_dir}"')
            updated = updated.replace(f"DATA_DIR={token}", f'DATA_DIR="{paths.vault_data_dir}"')
            updated = updated.replace(token, str(paths.vault_data_dir))
        updated = updated.replace(
            'RESTART_LOCK="${DATA_DIR}/haro-restart.lock"',
            f'CACHE_DIR="{paths.vault_cache_dir}"\nRESTART_LOCK="${{CACHE_DIR}}/haro-restart.lock"',
        )
        updated = updated.replace(
            "RESTART_LOCK=${DATA_DIR}/haro-restart.lock",
            f'CACHE_DIR="{paths.vault_cache_dir}"\nRESTART_LOCK="${{CACHE_DIR}}/haro-restart.lock"',
        )
        vault_hub_repo = paths.vault_code_repos_dir / "wecom-digital-employee-rs"
        if vault_hub_repo.is_dir():
            updated = updated.replace(
                _norm_str(paths.legacy_workspace_dir / "wecom-digital-employee-rs"),
                str(vault_hub_repo),
            )
        if "HARO_VAULT_ROOT=" not in updated:
            lines = updated.splitlines(keepends=True)
            insert_at = 1 if lines and lines[0].startswith("#!") else 0
            lines.insert(insert_at, f'export HARO_VAULT_ROOT="{paths.vault_root}"\n')
            updated = "".join(lines)
        if updated != orig:
            mode = paths.sidecar_run_sh.stat().st_mode & 0o777
            write_atomic_text(paths.sidecar_run_sh, updated, mode=mode)
            aligned.append("sidecar-run-sh")

    # 4. Lightweight active vault pointer
    if activate_pointer:
        ptr = {
            "version": 1,
            "vault_root": str(paths.vault_root),
            "updated_at": int(datetime.now().timestamp() * 1000),
        }
        write_atomic_text(paths.pointer_file, json.dumps(ptr, indent=2, ensure_ascii=False) + "\n")
        aligned.append("vault-pointer")

    return {"aligned": aligned}


def link_legacy_directories(paths: MigrationPaths) -> list[str]:
    """Optionally move verified legacy directories to timestamped backup and replace with symlinks."""
    linked: list[str] = []
    ts = datetime.now().strftime("%Y%m%d-%H%M%S")
    pairs = (
        (paths.legacy_code_repos, paths.vault_code_repos_dir),
        (paths.legacy_tasks_dir, paths.vault_tasks_dir),
        (paths.legacy_orch_dir, paths.vault_orch_dir),
    )
    for legacy_path, vault_target in pairs:
        if not vault_target.is_dir() or legacy_path.is_symlink():
            continue
        if not legacy_path.exists() or is_same_resolved_path(legacy_path, vault_target):
            continue
        bak_path = legacy_path.with_name(f"{legacy_path.name}.pre-vault-backup-{ts}")
        legacy_path.rename(bak_path)
        legacy_path.symlink_to(vault_target)
        linked.append(f"{legacy_path} -> {vault_target} (backup: {bak_path.name})")
    return linked


def verify_vault(paths: MigrationPaths, *, require_pointer: bool = False) -> dict[str, Any]:
    errors: list[str] = []
    warnings: list[str] = []
    checks: dict[str, Any] = {}

    manifest_path = paths.vault_root / VAULT_MANIFEST_FILENAME
    if not manifest_path.is_file():
        errors.append(f"缺少便携仓标识文件: {manifest_path}")
    else:
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            if manifest.get("version") != 1:
                errors.append(f".haro-vault.json 版本异常: {manifest.get('version')}")
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f".haro-vault.json 无法解析: {exc}")

    for sub in ("data", "conversations/orchestrator", "conversations/personas", "tasks", "code-repos", "skills", "credentials/ssh", "cache"):
        d = paths.vault_root / sub
        if not d.is_dir():
            errors.append(f"缺少必要目录: {d}")

    if paths.vault_ssh_dir.is_dir():
        mode = paths.vault_ssh_dir.stat().st_mode & 0o777
        if mode != 0o700:
            errors.append(f"credentials/ssh 权限应为 0700，当前为 {oct(mode)}")

    cfg_json = paths.vault_data_dir / "config.json"
    if cfg_json.is_file():
        try:
            cfg_obj = json.loads(cfg_json.read_text(encoding="utf-8"))
            ch = ((cfg_obj.get("settings") or {}).get("channels") or {})
            for name, ch_obj in ch.items():
                if isinstance(ch_obj, dict):
                    for key in SECRET_KEYS:
                        if ch_obj.get(key):
                            errors.append(f"data/config.json 意外包含明文密钥 channels.{name}.{key}")
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"data/config.json 读取失败: {exc}")

    db_path = paths.vault_data_dir / "state.db"
    if db_path.is_file():
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        try:
            integrity = conn.execute("PRAGMA integrity_check").fetchone()
            checks["sqlite_integrity"] = integrity[0] if integrity else "unknown"
            if not integrity or integrity[0] != "ok":
                errors.append(f"SQLite 完整性校验失败: {integrity}")

            legacy_prefixes = []
            for lp, vault_target in (
                (paths.legacy_tasks_dir, paths.vault_tasks_dir),
                (paths.legacy_orch_dir, paths.vault_orch_dir),
            ):
                if _norm_str(lp) != _norm_str(vault_target):
                    legacy_prefixes.append(_norm_str(lp))
                if not is_same_resolved_path(lp, vault_target):
                    try:
                        resolved_lp = _norm_str(lp.resolve())
                        if resolved_lp not in legacy_prefixes and resolved_lp != _norm_str(vault_target):
                            legacy_prefixes.append(resolved_lp)
                    except OSError:
                        pass
            stale_tasks = [
                row[0]
                for row in conn.execute("SELECT task_id, workspace_path FROM tasks").fetchall()
                if any(row[1] == lp or row[1].startswith(f"{lp}/") for lp in legacy_prefixes if lp)
            ]
            if stale_tasks:
                errors.append(f"tasks.workspace_path 仍含未迁移旧路径: {stale_tasks[:5]}")

            stale_res = [
                row[0]
                for row in conn.execute("SELECT resource_id, locator FROM epic_resources").fetchall()
                if any(row[1] == lp or row[1].startswith(f"{lp}/") for lp in legacy_prefixes if lp)
            ]
            if stale_res:
                errors.append(f"epic_resources.locator 仍含未迁移旧路径: {stale_res[:5]}")
        finally:
            conn.close()

    # Verify worktrees under tasks/ and code-repos/
    valid_worktrees = 0
    for root in (paths.vault_tasks_dir, paths.vault_code_repos_dir):
        if not root.is_dir():
            continue
        for dirpath, dirnames, _ in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in ("target", "node_modules", ".git")]
            dot_git = Path(dirpath) / ".git"
            if dot_git.is_file():
                proc = subprocess.run(
                    ["git", "-C", dirpath, "rev-parse", "--is-inside-work-tree"],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if proc.returncode != 0 or proc.stdout.strip() != "true":
                    errors.append(f"Git worktree 指针校验失败: {dirpath}: {proc.stderr.strip()}")
                else:
                    valid_worktrees += 1
    checks["verified_worktrees"] = valid_worktrees

    # Verify skills symlinks
    broken_links: list[str] = []
    for rel_dir in ENGINE_SKILLS_REL_DIRS:
        eng_dir = paths.home / rel_dir
        if not eng_dir.is_dir():
            continue
        for item in eng_dir.iterdir():
            if item.is_symlink() and not item.exists():
                broken_links.append(str(item))
    if broken_links:
        errors.append(f"存在失效技能软链接: {broken_links[:5]}")

    if require_pointer:
        if not paths.pointer_file.is_file():
            errors.append(f"缺少活跃便携仓指针文件: {paths.pointer_file}")
        else:
            ptr = json.loads(paths.pointer_file.read_text(encoding="utf-8"))
            if _norm_str(Path(str(ptr.get("vault_root") or ""))) != _norm_str(paths.vault_root):
                errors.append(f"指针路径不匹配: {ptr.get('vault_root')} != {paths.vault_root}")

    return {
        "ok": len(errors) == 0,
        "errors": errors,
        "warnings": warnings,
        "checks": checks,
    }


def plan_migration(paths: MigrationPaths) -> dict[str, Any]:
    mappings = build_path_mappings(paths)
    blockers = check_live_safety(paths)
    pending_tasks = 0
    pending_resources = 0
    legacy_db = paths.legacy_data_dir / "state.db"
    if legacy_db.is_file():
        conn = sqlite3.connect(f"file:{legacy_db}?mode=ro", uri=True)
        try:
            for (_, ws) in conn.execute("SELECT task_id, workspace_path FROM tasks").fetchall():
                if rewrite_prefixed_path(ws, mappings, paths.home) != ws:
                    pending_tasks += 1
            for (_, loc) in conn.execute("SELECT resource_id, locator FROM epic_resources").fetchall():
                if rewrite_prefixed_path(loc, mappings, paths.home) != loc:
                    pending_resources += 1
        finally:
            conn.close()

    return {
        "mode": "plan",
        "vault_root": str(paths.vault_root),
        "backup_dir": str(paths.backup_dir),
        "live_blockers": blockers,
        "mappings": mappings,
        "sources_present": {
            "legacy_data_dir": paths.legacy_data_dir.is_dir(),
            "legacy_state_db": legacy_db.is_file(),
            "legacy_orchestrator": paths.legacy_orch_dir.is_dir(),
            "legacy_tasks": paths.legacy_tasks_dir.is_dir(),
            "legacy_code_repos": paths.legacy_code_repos.is_dir(),
            "legacy_skills": paths.legacy_skills_dir.is_dir(),
        },
        "db_rows_to_rewrite": {
            "tasks": pending_tasks,
            "epic_resources": pending_resources,
        },
    }


def apply_migration(
    paths: MigrationPaths,
    *,
    force: bool = False,
    refresh_db: bool = False,
    activate_pointer: bool = True,
    link_legacy: bool = False,
) -> dict[str, Any]:
    if not force:
        blockers = check_live_safety(paths)
        if blockers:
            return {
                "ok": False,
                "blocked": True,
                "blockers": blockers,
            }

    mappings = build_path_mappings(paths)
    backup_info = create_pre_migration_backup(paths)
    manifest_path = ensure_vault_layout(paths)
    data_info = copy_legacy_data_files(paths, refresh_db=refresh_db)

    copied_trees = {
        "orchestrator": _copy_tree_contents(paths.legacy_orch_dir, paths.vault_orch_dir),
        "tasks": _copy_tree_contents(paths.legacy_tasks_dir, paths.vault_tasks_dir),
        "code_repos": _copy_tree_contents(paths.legacy_code_repos, paths.vault_code_repos_dir),
    }
    db_info = rewrite_vault_sqlite_paths(paths, mappings)
    wt_info = repair_git_worktrees(paths, mappings)
    skills_info = sync_skills_and_links(paths, mappings)
    ext_info = align_external_configs(paths, mappings, activate_pointer=activate_pointer)

    verification = verify_vault(paths, require_pointer=activate_pointer)
    linked_legacy = link_legacy_directories(paths) if (link_legacy and verification["ok"]) else []

    return {
        "ok": verification["ok"],
        "manifest": str(manifest_path),
        "backup": backup_info,
        "data": data_info,
        "copied_trees": copied_trees,
        "db": db_info,
        "worktrees": wt_info,
        "skills": skills_info,
        "external": ext_info,
        "linked_legacy": linked_legacy,
        "verification": verification,
    }


def build_paths_from_args(args: argparse.Namespace) -> MigrationPaths:
    home = Path(args.home).expanduser()
    vault_root = Path(args.vault_root).expanduser() if args.vault_root else (home / "haro")
    ts = datetime.now().strftime("%Y%m%d-%H%M%S")
    return MigrationPaths(
        home=home,
        vault_root=vault_root,
        legacy_data_dir=Path(args.legacy_data_dir).expanduser() if args.legacy_data_dir else (home / ".wecom-digital-employee-rs"),
        legacy_workspace_dir=Path(args.legacy_workspace_dir).expanduser() if args.legacy_workspace_dir else (home / "workspace"),
        legacy_code_repos=Path(args.legacy_code_repos).expanduser() if args.legacy_code_repos else (home / "code-repos"),
        legacy_skills_dir=Path(args.legacy_skills_dir).expanduser() if args.legacy_skills_dir else (home / ".agents/skills"),
        dev_skills_config=Path(args.dev_skills_config).expanduser() if args.dev_skills_config else (home / ".development-skills/config.json"),
        antigravity_projects_dir=Path(args.antigravity_projects_dir).expanduser() if args.antigravity_projects_dir else (home / ".gemini/config/projects"),
        sidecar_run_sh=Path(args.sidecar_run_sh).expanduser() if args.sidecar_run_sh else (home / ".gemini/config/sidecars/wecom-digital-employee/run.sh"),
        pointer_file=home / ".config/haro/vault.json",
        backup_dir=Path(args.backup_dir).expanduser() if args.backup_dir else (vault_root / "data/backups" / f"pre-vault-migration-{ts}"),
    )


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Migrate Haro environment into unified portable vault layout")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--plan", action="store_true", help="Dry-run plan only (default)")
    mode.add_argument("--apply", action="store_true", help="Execute backup-first migration")
    mode.add_argument("--verify", action="store_true", help="Verify vault integrity and pointers")

    parser.add_argument("--home", default=str(Path.home()), help="Home directory base")
    parser.add_argument("--vault-root", default=None, help="Target vault root (default <home>/haro)")
    parser.add_argument("--legacy-data-dir", default=None)
    parser.add_argument("--legacy-workspace-dir", default=None)
    parser.add_argument("--legacy-code-repos", default=None)
    parser.add_argument("--legacy-skills-dir", default=None)
    parser.add_argument("--dev-skills-config", default=None)
    parser.add_argument("--antigravity-projects-dir", default=None)
    parser.add_argument("--sidecar-run-sh", default=None)
    parser.add_argument("--backup-dir", default=None)
    parser.add_argument("--refresh-db", action="store_true", help="Refresh vault state.db from legacy DB")
    parser.add_argument("--no-activate", action="store_true", help="Do not write active vault pointer")
    parser.add_argument("--link-legacy", action="store_true", help="Move verified legacy dirs to backup and create compatibility symlinks")
    parser.add_argument("--force", action="store_true", help="Bypass live process/active task guard")
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    paths = build_paths_from_args(args)
    if args.apply:
        res = apply_migration(
            paths,
            force=args.force,
            refresh_db=args.refresh_db,
            activate_pointer=not args.no_activate,
            link_legacy=args.link_legacy,
        )
        ok = bool(res.get("ok"))
    elif args.verify:
        res = verify_vault(paths, require_pointer=not args.no_activate)
        ok = bool(res.get("ok"))
    else:
        res = plan_migration(paths)
        ok = True

    print(json.dumps(res, indent=2, ensure_ascii=False))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())

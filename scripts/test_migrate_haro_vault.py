#!/usr/bin/env python3
"""Isolated rehearsal unit tests for scripts/migrate_haro_vault.py."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import migrate_haro_vault as mhv  # noqa: E402


def _git(cwd: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(cwd), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"git {args} failed in {cwd}: {proc.stderr}")
    return proc.stdout.strip()


class MigrateHaroVaultTests(unittest.TestCase):
    def _build_synthetic_legacy_env(self, root: Path) -> mhv.MigrationPaths:
        home = root / "home"
        legacy_data = home / ".wecom-digital-employee-rs"
        legacy_ws = home / "workspace"
        legacy_orch = legacy_ws / "wecom-orchestrator-hub"
        legacy_tasks = legacy_ws / "wecom-tasks"
        legacy_repos = home / "code-repos"
        legacy_skills = home / ".agents/skills"
        claude_skills = home / ".claude/skills"
        dev_cfg = home / ".development-skills/config.json"
        projects_dir = home / ".gemini/config/projects"
        sidecar_sh = home / ".gemini/config/sidecars/wecom-digital-employee/run.sh"

        for d in (
            legacy_data / "backups/snap-1",
            legacy_orch,
            legacy_tasks,
            legacy_repos,
            legacy_skills / "custom-skill",
            claude_skills,
            dev_cfg.parent,
            projects_dir,
            sidecar_sh.parent,
        ):
            d.mkdir(parents=True, exist_ok=True)

        (legacy_data / "MEMORY.md").write_text("# Memory\n- keep portable\n", encoding="utf-8")
        (legacy_data / "haro.lock").write_text("", encoding="utf-8")
        (legacy_data / "last-restart.log").write_text("boot ok\n", encoding="utf-8")
        (legacy_orch / "AGENTS.md").write_text("# Hub\n", encoding="utf-8")
        (legacy_skills / "custom-skill/SKILL.md").write_text("---\nname: custom-skill\n---\n", encoding="utf-8")
        (claude_skills / "custom-skill").symlink_to(legacy_skills / "custom-skill")

        # Create real company repo + linked worktree inside legacy_tasks
        repo_a = legacy_repos / "sample-repo"
        repo_a.mkdir()
        _git(repo_a, "init", "-b", "main")
        _git(repo_a, "config", "user.email", "test@haro.local")
        _git(repo_a, "config", "user.name", "HaroTest")
        (repo_a / "README.md").write_text("hi\n", encoding="utf-8")
        _git(repo_a, "add", "README.md")
        _git(repo_a, "commit", "-m", "init")

        task_dir = legacy_tasks / "T-100-demo"
        task_dir.mkdir()
        task_wt = task_dir / "worktrees/sample-repo"
        task_wt.parent.mkdir(parents=True)
        _git(repo_a, "worktree", "add", "--no-track", "-b", "feat/demo", str(task_wt), "main")
        # Preserve local task build cache inside task_dir/worktrees/sample-repo/target
        (task_wt / "target").mkdir()
        (task_wt / "target/build.stamp").write_text("cached-artifact\n", encoding="utf-8")

        dev_cfg.write_text(json.dumps({"repositoriesRoot": str(legacy_repos)}), encoding="utf-8")
        (projects_dir / "orch.json").write_text(
            json.dumps({
                "id": "orch-1",
                "name": "哈罗中枢总管",
                "projectResources": {"resources": [{"folderUri": f"file://{legacy_orch}"}]},
            }),
            encoding="utf-8",
        )
        sidecar_sh.write_text(
            '#!/bin/sh\nDATA_DIR="${HOME}/.wecom-digital-employee-rs"\n'
            'RESTART_LOCK="${DATA_DIR}/haro-restart.lock"\n'
            f'cd {legacy_ws}/wecom-digital-employee-rs\n',
            encoding="utf-8",
        )
        os.chmod(sidecar_sh, 0o755)

        # Synthetic WAL state.db
        db_path = legacy_data / "state.db"
        conn = sqlite3.connect(str(db_path))
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        conn.execute("CREATE TABLE tasks (task_id TEXT PRIMARY KEY, short_id INTEGER, title TEXT, workspace_path TEXT, status TEXT)")
        conn.execute("CREATE TABLE epic_resources (resource_id TEXT PRIMARY KEY, epic_id TEXT, task_id TEXT, kind TEXT, locator TEXT, repo_root TEXT, UNIQUE(epic_id, kind, locator))")
        conn.execute("CREATE TABLE skill_candidates (candidate_id TEXT PRIMARY KEY, installed_path TEXT)")

        app_settings = {
            "bot_name": "哈罗",
            "channels": {"wecom": {"enabled": True, "bot_id": "b1", "secret": "s3cr3t"}},
            "workspace_root": "",
            "orchestrator_workspace": str(legacy_orch),
            "tasks_workspace_root": str(legacy_tasks),
            "repositories_root": "",
            "skills_install_root": str(legacy_skills),
            "bots": [
                {
                    "id": "bot-wecom-main",
                    "name": "哈罗",
                    "channel": "wecom",
                    "enabled": True,
                    "app_id": "b1",
                    "secret": "bot-s3cr3t",
                    "workspace_root": "",
                    "orchestrator_workspace": str(legacy_orch),
                    "tasks_workspace_root": str(legacy_tasks),
                    "repositories_root": "",
                }
            ],
        }
        conn.execute("INSERT INTO settings VALUES ('app_settings', ?)", (json.dumps(app_settings),))
        conn.execute(
            "INSERT INTO tasks VALUES ('T-100', 100, '迁移测试任务', ?, 'done')",
            (str(task_dir),),
        )
        conn.execute(
            "INSERT INTO epic_resources VALUES ('r1', 'e1', 'T-100', 'workspace', ?, NULL)",
            (str(task_dir),),
        )
        conn.execute(
            "INSERT INTO epic_resources VALUES ('r2', 'e1', 'T-100', 'artifact', ?, NULL)",
            (str(legacy_repos / "sample-repo/README.md"),),
        )
        conn.execute(
            "INSERT INTO epic_resources VALUES ('r3', 'e1', 'T-100', 'artifact', ?, NULL)",
            (str(legacy_ws / "wecom-digital-employee-rs/README.md"),),
        )
        conn.execute(
            "INSERT INTO skill_candidates VALUES ('sk1', ?)",
            (str(legacy_skills / "custom-skill"),),
        )
        conn.commit()
        conn.close()

        return mhv.MigrationPaths(
            home=home,
            vault_root=home / "haro",
            legacy_data_dir=legacy_data,
            legacy_workspace_dir=legacy_ws,
            legacy_code_repos=legacy_repos,
            legacy_skills_dir=legacy_skills,
            dev_skills_config=dev_cfg,
            antigravity_projects_dir=projects_dir,
            sidecar_run_sh=sidecar_sh,
            pointer_file=home / ".config/haro/vault.json",
            backup_dir=home / "haro/data/backups/pre-vault-migration-test",
        )

    def test_plan_dry_run_leaves_source_untouched_and_reports_counts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            paths = self._build_synthetic_legacy_env(Path(tmp))
            plan = mhv.plan_migration(paths)
            self.assertEqual(plan["live_blockers"], [])
            self.assertEqual(plan["db_rows_to_rewrite"]["tasks"], 1)
            self.assertEqual(plan["db_rows_to_rewrite"]["epic_resources"], 2)
            self.assertFalse(paths.vault_root.exists())

    def test_apply_is_idempotent_rewrites_db_worktrees_skills_and_preserves_task_cache(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            paths = self._build_synthetic_legacy_env(Path(tmp))
            res1 = mhv.apply_migration(paths)
            self.assertTrue(res1["ok"], f"first apply failed: {res1}")
            self.assertTrue(res1["verification"]["ok"])
            self.assertGreaterEqual(res1["worktrees"]["repaired_dot_git_files"], 1)
            self.assertGreaterEqual(res1["worktrees"]["repaired_worktree_backrefs"], 1)
            self.assertEqual(res1["verification"]["checks"]["verified_worktrees"], 1)

            # Task build caches remain inside tasks/<task_dir>/ and NOT in global cache/
            migrated_stamp = paths.vault_tasks_dir / "T-100-demo/worktrees/sample-repo/target/build.stamp"
            self.assertTrue(migrated_stamp.is_file())
            self.assertFalse((paths.vault_cache_dir / "haro.lock").exists())
            self.assertTrue((paths.vault_cache_dir / "last-restart.log").is_file())

            # Rewritten git worktree inside vault points into vault/code-repos and passes git worktree list
            wt_list = _git(paths.vault_code_repos_dir / "sample-repo", "worktree", "list")
            self.assertIn(str(paths.vault_tasks_dir / "T-100-demo/worktrees/sample-repo"), wt_list)

            # data/config.json exists and contains NO secrets
            cfg_text = (paths.vault_data_dir / "config.json").read_text(encoding="utf-8")
            self.assertNotIn("s3cr3t", cfg_text)
            cfg_json = json.loads(cfg_text)
            self.assertEqual(cfg_json["settings"]["workspace_root"], str(paths.vault_root))
            self.assertEqual(cfg_json["settings"]["bots"][0]["orchestrator_workspace"], "")

            # Symlinks in ~/.claude/skills now resolve cleanly through vault/skills
            claude_link = paths.home / ".claude/skills/custom-skill"
            self.assertTrue(claude_link.is_symlink())
            self.assertEqual(claude_link.resolve(), (paths.vault_skills_dir / "custom-skill").resolve())

            # External config & pointer alignment
            dev_cfg = json.loads(paths.dev_skills_config.read_text(encoding="utf-8"))
            self.assertEqual(dev_cfg["repositoriesRoot"], str(paths.vault_code_repos_dir))
            ptr = json.loads(paths.pointer_file.read_text(encoding="utf-8"))
            self.assertEqual(ptr["vault_root"], str(paths.vault_root))

            sidecar_text = paths.sidecar_run_sh.read_text(encoding="utf-8")
            self.assertIn(f'export HARO_VAULT_ROOT="{paths.vault_root}"', sidecar_text)
            self.assertIn(f'CACHE_DIR="{paths.vault_cache_dir}"', sidecar_text)
            self.assertIn('RESTART_LOCK="${CACHE_DIR}/haro-restart.lock"', sidecar_text)

            # Second apply run is completely idempotent
            res2 = mhv.apply_migration(paths)
            self.assertTrue(res2["ok"])
            self.assertFalse(res2["data"]["db_copied"])
            self.assertEqual(res2["db"]["tasks_updated"], 0)
            self.assertEqual(res2["worktrees"]["repaired_dot_git_files"], 0)

            # Unmigrated sibling directory under legacy_ws (e.g. wecom-digital-employee-rs) is preserved untouched
            conn = sqlite3.connect(str(paths.vault_data_dir / "state.db"))
            kept = conn.execute(
                "SELECT locator FROM epic_resources WHERE resource_id = 'r3'"
            ).fetchone()[0]
            conn.close()
            self.assertEqual(kept, str(paths.legacy_workspace_dir / "wecom-digital-employee-rs/README.md"))

    def test_apply_blocks_when_active_task_exists_unless_forced(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            paths = self._build_synthetic_legacy_env(Path(tmp))
            conn = sqlite3.connect(str(paths.legacy_data_dir / "state.db"))
            conn.execute(
                "INSERT INTO tasks VALUES ('T-999', 999, '运行中的其他任务', ?, 'running')",
                (str(paths.legacy_tasks_dir / "T-999"),),
            )
            conn.commit()
            conn.close()

            blocked = mhv.apply_migration(paths)
            self.assertFalse(blocked["ok"])
            self.assertTrue(blocked["blocked"])
            self.assertTrue(any("#999" in item for item in blocked["blockers"]))

    def test_link_legacy_verify_and_rerun_remain_valid_and_multi_bot_primary_matches_rust(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            paths = self._build_synthetic_legacy_env(Path(tmp))
            # Verify primary-bot matching when bots[0] is disabled/non-wecom and bots[1] is enabled wecom
            conn = sqlite3.connect(str(paths.legacy_data_dir / "state.db"))
            cfg = json.loads(
                conn.execute("SELECT value FROM settings WHERE key='app_settings'").fetchone()[0]
            )
            cfg["bots"] = [
                {
                    "id": "bot-feishu-disabled",
                    "name": "飞书停用",
                    "channel": "feishu",
                    "enabled": False,
                    "workspace_root": "",
                    "orchestrator_workspace": str(paths.legacy_workspace_dir / "wecom-tasks"),
                    "tasks_workspace_root": str(paths.legacy_tasks_dir),
                    "repositories_root": "",
                },
                {
                    "id": "bot-wecom-ops/1",
                    "name": "企微运维",
                    "channel": "wecom",
                    "enabled": True,
                    "workspace_root": "",
                    "orchestrator_workspace": str(paths.legacy_orch_dir),
                    "tasks_workspace_root": str(paths.legacy_tasks_dir),
                    "repositories_root": "",
                },
            ]
            conn.execute("UPDATE settings SET value=? WHERE key='app_settings'", (json.dumps(cfg),))
            conn.commit()
            conn.close()

            res1 = mhv.apply_migration(paths, link_legacy=True)
            self.assertTrue(res1["ok"], f"link_legacy first apply failed: {res1}")
            self.assertTrue(paths.legacy_code_repos.is_symlink())
            self.assertEqual(paths.legacy_code_repos.resolve(), paths.vault_code_repos_dir.resolve())
            self.assertTrue(paths.legacy_tasks_dir.is_symlink())
            self.assertEqual(paths.legacy_tasks_dir.resolve(), paths.vault_tasks_dir.resolve())

            # Post-symlink standalone --verify and second --apply must both pass cleanly!
            ver = mhv.verify_vault(paths, require_pointer=True)
            self.assertTrue(ver["ok"], f"post link_legacy verify failed: {ver}")

            res2 = mhv.apply_migration(paths, link_legacy=True)
            self.assertTrue(res2["ok"], f"second apply after link_legacy failed: {res2}")
            self.assertEqual(res2["db"]["tasks_updated"], 0)
            self.assertEqual(res2["worktrees"]["repaired_dot_git_files"], 0)

            cfg_out = json.loads((paths.vault_data_dir / "config.json").read_text(encoding="utf-8"))["settings"]
            self.assertEqual(cfg_out["skills_install_root"], "")
            self.assertEqual(cfg_out["bots"][1]["orchestrator_workspace"], "")


if __name__ == "__main__":
    unittest.main()

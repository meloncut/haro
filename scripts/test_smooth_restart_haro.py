#!/usr/bin/env python3
"""Unit tests for smooth_restart_haro.py lock/port/process/task readiness guards."""

from __future__ import annotations

import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import smooth_restart_haro as srh  # noqa: E402


class SmoothRestartHaroTests(unittest.TestCase):
    def test_is_lock_free_respects_cross_process_flock(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock_path = Path(tmp) / "haro.lock"
            self.assertTrue(srh.is_lock_free(lock_path))

            proc = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    (
                        "import fcntl, sys, time\n"
                        "with open(sys.argv[1], 'a+b') as fh:\n"
                        "    fcntl.flock(fh.fileno(), fcntl.LOCK_EX)\n"
                        "    print('locked', flush=True)\n"
                        "    time.sleep(0.5)\n"
                    ),
                    str(lock_path),
                ],
                stdout=subprocess.PIPE,
                text=True,
            )
            try:
                assert proc.stdout is not None
                line = proc.stdout.readline().strip()
                self.assertEqual(line, "locked")
                self.assertFalse(srh.is_lock_free(lock_path))
                proc.wait(timeout=5)
                self.assertTrue(srh.is_lock_free(lock_path))
            finally:
                if proc.stdout is not None:
                    proc.stdout.close()
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()

    def test_wait_until_stopped_and_released_waits_for_both_lock_and_port(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock_path = Path(tmp) / "haro.lock"
            srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            srv.bind(("127.0.0.1", 0))
            srv.listen(1)
            port = srv.getsockname()[1]

            self.assertFalse(srh.is_tcp_port_free(port))

            def release_later() -> None:
                time.sleep(0.25)
                srv.close()

            t = threading.Thread(target=release_later)
            t.start()
            ok = srh.wait_until_stopped_and_released(
                tracked_pids=[],
                lock_path=lock_path,
                port=port,
                timeout_sec=2.0,
                poll_sec=0.05,
                find_pids_fn=lambda: [],
            )
            t.join()
            self.assertTrue(ok)
            self.assertTrue(srh.is_tcp_port_free(port))

    def test_wait_until_stopped_and_released_checks_tracked_pid_liveness(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock_path = Path(tmp) / "haro.lock"
            srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            srv.bind(("127.0.0.1", 0))
            srv.listen(1)
            port = srv.getsockname()[1]
            srv.close()

            # 即使 find_pids_fn 已空且端口已释放，若 tracked_pids 中尚有未退出进程也必须继续等待
            alive = {"flag": True}

            def finish_tracked() -> None:
                time.sleep(0.2)
                alive["flag"] = False

            t = threading.Thread(target=finish_tracked)
            t.start()
            ok = srh.wait_until_stopped_and_released(
                tracked_pids=[424242],
                lock_path=lock_path,
                port=port,
                timeout_sec=2.0,
                poll_sec=0.05,
                find_pids_fn=lambda: [],
                is_pid_alive_fn=lambda pid: alive["flag"] and pid == 424242,
            )
            t.join()
            self.assertTrue(ok)

    def test_wait_until_stopped_and_released_times_out_if_port_still_held(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock_path = Path(tmp) / "haro.lock"
            srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            srv.bind(("127.0.0.1", 0))
            srv.listen(1)
            port = srv.getsockname()[1]
            try:
                ok = srh.wait_until_stopped_and_released(
                    tracked_pids=[],
                    lock_path=lock_path,
                    port=port,
                    timeout_sec=0.2,
                    poll_sec=0.05,
                    find_pids_fn=lambda: [],
                )
                self.assertFalse(ok)
            finally:
                srv.close()

    def test_parse_wecom_desktop_comm_lines_ignores_wrappers_and_self(self) -> None:
        sample = "\n".join(
            [
                "101 /Applications/Haro.app/Contents/MacOS/wecom-desktop",
                "102 /Users/mafty/workspace/my repo/target/release/wecom-desktop",
                "104 /bin/sh",
                "105 /Users/mafty/.pyenv/versions/3.11.15/bin/python3",
                "106 /Applications/Haro.app/Contents/MacOS/wecom-desktop",
            ]
        )
        self.assertEqual(
            srh.parse_wecom_desktop_comm_lines(sample, self_pid=106),
            [101, 102],
        )
        self.assertEqual(
            srh.parse_wecom_desktop_comm_lines(sample, self_pid=None),
            [101, 102, 106],
        )

    def test_inspect_task_and_others_blocks_on_running_and_unnotified_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            db_path = Path(tmp) / "state.db"
            conn = sqlite3.connect(db_path)
            conn.execute(
                "CREATE TABLE tasks (task_id TEXT PRIMARY KEY, status TEXT NOT NULL)"
            )
            conn.execute(
                "CREATE TABLE task_subscriptions (task_id TEXT NOT NULL, notified INTEGER NOT NULL)"
            )
            conn.execute("INSERT INTO tasks VALUES ('T-main', 'done')")
            conn.execute("INSERT INTO task_subscriptions VALUES ('T-main', 0)")
            conn.execute("INSERT INTO tasks VALUES ('T-wait', 'waiting_approval')")
            conn.execute("INSERT INTO tasks VALUES ('T-other', 'running')")
            conn.commit()
            conn.close()

            status, all_notified, others = srh.inspect_task_and_others(db_path, "T-main")
            self.assertEqual(status, "done")
            self.assertFalse(all_notified)
            self.assertEqual(others, [("T-wait", "waiting_approval"), ("T-other", "running")])

            # 通知送达后，尚有 waiting_approval 仍须阻止重启
            conn = sqlite3.connect(db_path)
            conn.execute("UPDATE task_subscriptions SET notified = 1 WHERE task_id = 'T-main'")
            conn.execute("UPDATE tasks SET status = 'done' WHERE task_id = 'T-other'")
            conn.commit()
            conn.close()

            status, all_notified, others = srh.inspect_task_and_others(db_path, "T-main")
            self.assertEqual(status, "done")
            self.assertTrue(all_notified)
            self.assertEqual(others, [("T-wait", "waiting_approval")])

    def test_build_clean_open_env_strips_worker_identity_vars_only(self) -> None:
        base = {
            "HOME": "/Users/mafty",
            "PATH": "/usr/bin",
            "ANTIGRAVITY_AGENT": "1",
            "ANTIGRAVITY_CONVERSATION_ID": "conv-1",
            "ANTIGRAVITY_TRAJECTORY_ID": "traj-1",
            "ANTIGRAVITY_PROJECT_ID": "aaa46518-d49b-4180-8525-1277b5aa7f1f",
            "ANTIGRAVITY_SOURCE_METADATA": '{"tool":{"conversationId":"conv-1"}}',
            "ANTIGRAVITY_LS_ADDRESS": "127.0.0.1:59824",
            "ANTIGRAVITY_CSRF_TOKEN": "tok-123",
        }
        cleaned_live_ls = srh.build_clean_open_env(base, ls_reachable_fn=lambda _a: True)
        self.assertEqual(cleaned_live_ls["HOME"], "/Users/mafty")
        self.assertEqual(cleaned_live_ls["PATH"], "/usr/bin")
        self.assertEqual(cleaned_live_ls["ANTIGRAVITY_LS_ADDRESS"], "127.0.0.1:59824")
        self.assertEqual(cleaned_live_ls["ANTIGRAVITY_CSRF_TOKEN"], "tok-123")
        for key in srh.SCRUBBED_WORKER_ENV_KEYS:
            self.assertNotIn(key, cleaned_live_ls)

        cleaned_dead_ls = srh.build_clean_open_env(base, ls_reachable_fn=lambda _a: False)
        for key in srh.STALE_LS_ENV_KEYS:
            self.assertNotIn(key, cleaned_dead_ls)

    def test_find_wecom_desktop_pids_drops_exited_and_probe_pids(self) -> None:
        ps_all = (
            "101 /Applications/Haro.app/Contents/MacOS/wecom-desktop\n"
            "102 /Applications/Haro.app/Contents/MacOS/wecom-desktop\n"
            "103 /Applications/Haro.app/Contents/MacOS/wecom-desktop\n"
        )
        args_map = {
            101: "/Applications/Haro.app/Contents/MacOS/wecom-desktop",
            102: "/Applications/Haro.app/Contents/MacOS/wecom-desktop --probe-running",
            103: None,  # 模拟探针进程在两次 ps 调用间已退出
        }
        live_main = srh.find_wecom_desktop_pids(
            include_probes=False,
            read_all_comms_fn=lambda: ps_all,
            read_pid_args_fn=lambda pid: args_map.get(pid),
        )
        self.assertEqual(live_main, [101])

        live_all = srh.find_wecom_desktop_pids(
            include_probes=True,
            read_all_comms_fn=lambda: ps_all,
            read_pid_args_fn=lambda pid: args_map.get(pid),
        )
        self.assertEqual(live_all, [101, 102])

    def test_smooth_restart_sidecar_handoff_releases_lock_before_relaunch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            restart_lock = data_dir / "haro-restart.lock"
            pids_state = {"pids": []}
            open_calls: list[str] = []
            lock_was_free_during_relaunch = {"ok": False}

            def fake_find_pids() -> list[int]:
                if pids_state["pids"]:
                    return list(pids_state["pids"])
                # 只有 haro-restart.lock 已被释放后，模拟 sidecar 才会拉起新进程
                if restart_lock.exists() and srh.is_lock_free(restart_lock):
                    lock_was_free_during_relaunch["ok"] = True
                    pids_state["pids"] = [99001]
                return list(pids_state["pids"])

            rc = srh.smooth_restart(
                data_dir=data_dir,
                app_path="/Applications/Haro.app",
                port=18787,
                wait_task_id=None,
                no_wait_tasks=True,
                grace_sleep_sec=0.0,
                max_wait_sec=5.0,
                log=lambda _m: None,
                find_pids_fn=fake_find_pids,
                find_port_pids_fn=lambda _p: [],
                is_pid_alive_fn=lambda _pid: False,
                is_lock_free_fn=lambda _lp: True,
                is_port_free_fn=lambda _port: True,
                fetch_state_fn=lambda _port: {
                    "status_code": 0,
                    "data": {"channels": [{"kind": "wecom", "online": True}]},
                },
                sidecar_active_fn=lambda: True,
                launch_open_fn=lambda app: open_calls.append(app) or True,
                sidecar_wait_sec=1.0,
                api_probe_timeout_sec=1.0,
                stabilize_sleep_sec=0.0,
            )
            self.assertEqual(rc, 0)
            self.assertTrue(lock_was_free_during_relaunch["ok"])
            self.assertEqual(open_calls, [])

    def test_smooth_restart_sidecar_timeout_falls_back_to_clean_open(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            pids_state = {"pids": []}
            open_calls: list[str] = []

            def fake_open(app: str) -> bool:
                open_calls.append(app)
                pids_state["pids"] = [99002]
                return True

            rc = srh.smooth_restart(
                data_dir=data_dir,
                app_path="/Applications/Haro.app",
                port=18787,
                wait_task_id=None,
                no_wait_tasks=True,
                grace_sleep_sec=0.0,
                max_wait_sec=5.0,
                log=lambda _m: None,
                find_pids_fn=lambda: list(pids_state["pids"]),
                find_port_pids_fn=lambda _p: [],
                is_pid_alive_fn=lambda _pid: False,
                is_lock_free_fn=lambda _lp: True,
                is_port_free_fn=lambda _port: True,
                fetch_state_fn=lambda _port: {
                    "status_code": 0,
                    "data": {"channels": [{"kind": "wecom", "online": True}]},
                }
                if pids_state["pids"]
                else None,
                sidecar_active_fn=lambda: True,
                launch_open_fn=fake_open,
                sidecar_wait_sec=0.1,
                api_probe_timeout_sec=1.0,
                stabilize_sleep_sec=0.0,
            )
            self.assertEqual(rc, 0)
            self.assertEqual(open_calls, ["/Applications/Haro.app"])

    def test_smooth_restart_without_sidecar_uses_open_directly(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            pids_state = {"pids": []}
            open_calls: list[str] = []

            def fake_open(app: str) -> bool:
                open_calls.append(app)
                pids_state["pids"] = [99003]
                return True

            rc = srh.smooth_restart(
                data_dir=data_dir,
                app_path="/Applications/Haro.app",
                port=18787,
                wait_task_id=None,
                no_wait_tasks=True,
                grace_sleep_sec=0.0,
                max_wait_sec=5.0,
                log=lambda _m: None,
                find_pids_fn=lambda: list(pids_state["pids"]),
                find_port_pids_fn=lambda _p: [],
                is_pid_alive_fn=lambda _pid: False,
                is_lock_free_fn=lambda _lp: True,
                is_port_free_fn=lambda _port: True,
                fetch_state_fn=lambda _port: {
                    "status_code": 0,
                    "data": {"channels": [{"kind": "wecom", "online": True}]},
                }
                if pids_state["pids"]
                else None,
                sidecar_active_fn=lambda: False,
                launch_open_fn=fake_open,
                sidecar_wait_sec=1.0,
                api_probe_timeout_sec=1.0,
                stabilize_sleep_sec=0.0,
            )
            self.assertEqual(rc, 0)
            self.assertEqual(open_calls, ["/Applications/Haro.app"])

    def test_make_logger_rotates_oversized_log_preserving_recent_lines(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "last-restart.log"
            old_lines = [f"[2026-12-01 00:00:{i % 60:02d}] old line #{i:04d} payload" for i in range(200)]
            log_path.write_text("\n".join(old_lines) + "\n", encoding="utf-8")
            initial_size = log_path.stat().st_size
            self.assertGreater(initial_size, 4096)

            log = srh.make_logger(log_path, max_bytes=4096, keep_bytes=2048)
            log("fresh restart marker")

            rotated_text = log_path.read_text(encoding="utf-8")
            rotated_size = log_path.stat().st_size
            self.assertLessEqual(rotated_size, 2500)
            self.assertNotIn("old line #0000", rotated_text)
            self.assertIn("old line #0199", rotated_text)
            self.assertIn("fresh restart marker", rotated_text)
            # 确认截断首行完整以 `[` 开头，不截断出半行
            first_line = rotated_text.splitlines()[0]
            self.assertTrue(first_line.startswith("[2026-12-01 "), f"first_line={first_line!r}")

    def test_resolve_runtime_dirs_for_vault_splits_data_and_cache(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            legacy_data, legacy_cache = srh.resolve_runtime_dirs(home=home, env={})
            self.assertEqual(legacy_data, home / ".wecom-digital-employee-rs")
            self.assertEqual(legacy_cache, home / ".wecom-digital-employee-rs")

            vault = home / "haro"
            (vault / "data").mkdir(parents=True)
            (vault / "cache").mkdir(parents=True)
            (vault / ".haro-vault.json").write_text('{"version":1}', encoding="utf-8")

            v_data, v_cache = srh.resolve_runtime_dirs(home=home, env={})
            self.assertEqual(v_data, vault / "data")
            self.assertEqual(v_cache, vault / "cache")

            # 传入 data_dir 指向 <vault>/data 时，自动将锁与日志分流到 <vault>/cache
            resolved_data, resolved_cache = srh.resolve_runtime_dirs(data_dir=v_data)
            self.assertEqual(resolved_data, v_data)
            self.assertEqual(resolved_cache, v_cache)

            # smooth_restart 实际持锁落在 cache_dir/haro-restart.lock，不污染 data_dir
            pids_state = {"pids": []}
            rc = srh.smooth_restart(
                data_dir=v_data,
                cache_dir=v_cache,
                app_path="/Applications/Haro.app",
                port=18787,
                wait_task_id=None,
                no_wait_tasks=True,
                grace_sleep_sec=0.0,
                max_wait_sec=2.0,
                log=lambda _m: None,
                find_pids_fn=lambda: list(pids_state["pids"]),
                find_port_pids_fn=lambda _p: [],
                is_pid_alive_fn=lambda _p: False,
                is_lock_free_fn=lambda _lp: True,
                is_port_free_fn=lambda _port: True,
                fetch_state_fn=lambda _p: {"status_code": 0, "data": {"channels": [{"kind": "wecom", "online": True}]}} if pids_state["pids"] else None,
                sidecar_active_fn=lambda: False,
                launch_open_fn=lambda _a: (pids_state.__setitem__("pids", [99004]) is None),
                sidecar_wait_sec=0.1,
                api_probe_timeout_sec=1.0,
                stabilize_sleep_sec=0.0,
            )
            self.assertEqual(rc, 0)
            self.assertTrue((v_cache / "haro-restart.lock").is_file())
            self.assertFalse((v_data / "haro-restart.lock").exists())

    def test_allow_interrupt_others_waits_for_target_only_and_hands_off_active_tasks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            db_path = Path(tmp) / "state.db"
            conn = sqlite3.connect(db_path)
            conn.execute("CREATE TABLE tasks (task_id TEXT PRIMARY KEY, status TEXT NOT NULL)")
            conn.execute(
                "CREATE TABLE task_subscriptions (task_id TEXT NOT NULL, notified INTEGER NOT NULL)"
            )
            conn.execute("INSERT INTO tasks VALUES ('T-self', 'done')")
            conn.execute("INSERT INTO task_subscriptions VALUES ('T-self', 1)")
            conn.execute("INSERT INTO tasks VALUES ('T-other-running', 'running')")
            conn.commit()
            conn.close()

            logs: list[str] = []
            # 默认模式必须被其他运行中任务阻塞（超时返回 False）
            blocked = srh.wait_for_tasks_ready(
                db_path=db_path,
                wait_task_id="T-self",
                max_wait_sec=0.15,
                poll_sec=0.05,
                grace_sleep_sec=0.0,
                log=logs.append,
                allow_interrupt_others=False,
            )
            self.assertFalse(blocked)

            # 开启 allow_interrupt_others 后，目标任务结单且已通知即可安全放行（其余任务交由重启后自动续跑）
            logs.clear()
            ready = srh.wait_for_tasks_ready(
                db_path=db_path,
                wait_task_id="T-self",
                max_wait_sec=0.5,
                poll_sec=0.05,
                grace_sleep_sec=0.0,
                log=logs.append,
                allow_interrupt_others=True,
            )
            self.assertTrue(ready)
            self.assertTrue(any("auto-resume handoff" in line for line in logs))

            # 若目标任务尚未结单，即使开启 allow_interrupt_others 也必须继续等待
            conn = sqlite3.connect(db_path)
            conn.execute("UPDATE tasks SET status = 'running' WHERE task_id = 'T-self'")
            conn.commit()
            conn.close()
            still_blocked = srh.wait_for_tasks_ready(
                db_path=db_path,
                wait_task_id="T-self",
                max_wait_sec=0.15,
                poll_sec=0.05,
                grace_sleep_sec=0.0,
                log=lambda _m: None,
                allow_interrupt_others=True,
            )
            self.assertFalse(still_blocked)

            args = srh.parse_args(["--wait-task", "T-self", "--allow-interrupt-others"])
            self.assertTrue(args.allow_interrupt_others)


if __name__ == "__main__":
    unittest.main()

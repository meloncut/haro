#!/usr/bin/env python3
"""Smooth restart helper for /Applications/Haro.app.

Waits for active hub tasks (and optional target task notification + WS flush grace),
serializes via <data_dir>/haro-restart.lock so Antigravity sidecar cannot race,
discovers live wecom-desktop processes right before teardown, verifies BOTH haro.lock
and TCP port are completely released, then launches /Applications/Haro.app and verifies
single-instance health.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import signal
import socket
import sqlite3
import subprocess
import sys
import time
import urllib.request
from collections.abc import Mapping
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path
from typing import Iterator

DEFAULT_DATA_DIR = Path.home() / ".wecom-digital-employee-rs"
DEFAULT_VAULT_POINTER = Path.home() / ".config/haro/vault.json"
DEFAULT_LEGACY_VAULT_POINTER = (
    Path.home() / ".wecom-digital-employee-rs/vault-pointer.json"
)
DEFAULT_VAULT_ROOT = Path.home() / "haro"
VAULT_MANIFEST_FILENAME = ".haro-vault.json"
DEFAULT_APP_PATH = "/Applications/Haro.app"
DEFAULT_PORT = 8787
DEFAULT_SIDECAR_RUN_SH = (
    Path.home() / ".gemini/config/sidecars/wecom-digital-employee/run.sh"
)
SCRUBBED_WORKER_ENV_KEYS = (
    "ANTIGRAVITY_AGENT",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_TRAJECTORY_ID",
    "ANTIGRAVITY_PROJECT_ID",
    "ANTIGRAVITY_SOURCE_METADATA",
)
STALE_LS_ENV_KEYS = (
    "ANTIGRAVITY_LS_ADDRESS",
    "ANTIGRAVITY_CSRF_TOKEN",
)


MAX_RESTART_LOG_BYTES = 2 * 1024 * 1024
KEEP_RESTART_LOG_BYTES = 1024 * 1024


def rotate_log_if_needed(
    log_path: Path,
    max_bytes: int = MAX_RESTART_LOG_BYTES,
    keep_bytes: int = KEEP_RESTART_LOG_BYTES,
) -> bool:
    """When log_path exceeds max_bytes, atomically keep only the trailing keep_bytes aligned on newline."""
    try:
        if not log_path.is_file():
            return False
        size = log_path.stat().st_size
        if size <= max_bytes:
            return False
        read_len = max(1, min(size, keep_bytes))
        with log_path.open("rb") as fh:
            fh.seek(max(0, size - read_len))
            tail = fh.read(read_len)
        nl = tail.find(b"\n")
        if nl != -1 and nl + 1 < len(tail):
            tail = tail[nl + 1 :]
        tmp_path = log_path.with_name(f"{log_path.name}.tmp.{os.getpid()}")
        with tmp_path.open("wb") as out:
            out.write(tail)
        os.replace(tmp_path, log_path)
        return True
    except OSError:
        return False


def make_logger(
    log_path: Path,
    max_bytes: int = MAX_RESTART_LOG_BYTES,
    keep_bytes: int = KEEP_RESTART_LOG_BYTES,
):
    log_path.parent.mkdir(parents=True, exist_ok=True)
    rotate_log_if_needed(log_path, max_bytes=max_bytes, keep_bytes=keep_bytes)

    def log(msg: str) -> None:
        ts = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
        line = f"[{ts}] {msg}"
        log_path.parent.mkdir(parents=True, exist_ok=True)
        rotate_log_if_needed(log_path, max_bytes=max_bytes, keep_bytes=keep_bytes)
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(line + "\n")

    return log


def load_port_from_db(db_path: Path, default_port: int = DEFAULT_PORT) -> int:
    if not db_path.is_file():
        return default_port
    try:
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
        try:
            row = conn.execute(
                "SELECT value FROM settings WHERE key = 'app_settings'"
            ).fetchone()
            if row and row[0]:
                cfg = json.loads(row[0])
                port = int(cfg.get("port", default_port))
                if 1 <= port <= 65535:
                    return port
        finally:
            conn.close()
    except Exception:
        pass
    return default_port


def parse_haro_desktop_comm_lines(
    ps_comm_output: str,
    self_pid: int | None = None,
) -> list[int]:
    """Parse `ps -ax -o pid=,comm=` output (full executable path, no args) into wecom-desktop PIDs."""
    pids: set[int] = set()
    for raw in ps_comm_output.splitlines():
        line = raw.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if len(parts) < 2 or not parts[0].isdigit():
            continue
        pid = int(parts[0])
        if self_pid is not None and pid == self_pid:
            continue
        exe_path = parts[1].strip()
        if Path(exe_path).name in ("haro-desktop", "Haro", "Haro.exe", "wecom-desktop"):
            pids.add(pid)
    return sorted(pids)


def _default_read_pid_args(pid: int) -> str | None:
    try:
        comm = subprocess.check_output(
            ["ps", "-p", str(pid), "-o", "comm="],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
        if Path(comm).name not in ("haro-desktop", "Haro", "Haro.exe", "wecom-desktop"):
            return None
        return subprocess.check_output(
            ["ps", "-p", str(pid), "-o", "args="],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except subprocess.CalledProcessError:
        return None


def is_live_haro_desktop_pid(
    pid: int,
    *,
    include_probes: bool = False,
    read_pid_args_fn=None,
) -> bool:
    """Return True only if `pid` is still a live `wecom-desktop` process (not an exited probe)."""
    reader = _default_read_pid_args if read_pid_args_fn is None else read_pid_args_fn
    args = reader(pid)
    if args is None or not args.strip():
        return False
    if not include_probes and "--probe-running" in args.split():
        return False
    return True


def find_haro_desktop_pids(
    include_probes: bool = False,
    read_all_comms_fn=None,
    read_pid_args_fn=None,
) -> list[int]:
    if read_all_comms_fn is None:
        try:
            out = subprocess.check_output(
                ["ps", "-ax", "-o", "pid=,comm="],
                text=True,
                stderr=subprocess.DEVNULL,
            )
        except subprocess.CalledProcessError:
            return []
    else:
        out = read_all_comms_fn()
    candidates = parse_haro_desktop_comm_lines(out, self_pid=os.getpid())
    return [
        pid
        for pid in candidates
        if is_live_haro_desktop_pid(
            pid,
            include_probes=include_probes,
            read_pid_args_fn=read_pid_args_fn,
        )
    ]


def find_haro_port_listener_pids(port: int) -> list[int]:
    try:
        out = subprocess.check_output(
            ["lsof", "-nP", f"-tiTCP:{port}", "-sTCP:LISTEN"],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except (subprocess.CalledProcessError, FileNotFoundError):
        return []
    pids: list[int] = []
    for line in out.splitlines():
        s = line.strip()
        if not s.isdigit():
            continue
        pid = int(s)
        if pid == os.getpid():
            continue
        try:
            comm = subprocess.check_output(
                ["ps", "-p", str(pid), "-o", "comm="],
                text=True,
                stderr=subprocess.DEVNULL,
            ).strip()
        except subprocess.CalledProcessError:
            comm = ""
        if parse_haro_desktop_comm_lines(f"{pid} {comm}", self_pid=os.getpid()):
            pids.append(pid)
    return pids


def is_pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def is_lock_free(lock_path: Path) -> bool:
    if not lock_path.exists():
        return True
    try:
        with lock_path.open("rb") as fh:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
            return True
    except BlockingIOError:
        return False
    except FileNotFoundError:
        return True


def is_tcp_port_free(port: int, host: str = "127.0.0.1") -> bool:
    probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        probe.settimeout(0.2)
        if probe.connect_ex((host, port)) == 0:
            return False
    except OSError:
        pass
    finally:
        probe.close()

    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind((host, port))
        return True
    except OSError:
        return False
    finally:
        sock.close()


def inspect_task_and_others(
    db_path: Path, wait_task_id: str | None
) -> tuple[str, bool, list[tuple[str, str]]]:
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
    try:
        if wait_task_id:
            row = conn.execute(
                "SELECT status FROM tasks WHERE task_id = ?", (wait_task_id,)
            ).fetchone()
            status = row[0] if row else "missing"
            subs = conn.execute(
                "SELECT notified FROM task_subscriptions WHERE task_id = ?",
                (wait_task_id,),
            ).fetchall()
            all_notified = (len(subs) == 0) or all(r[0] != 0 for r in subs)
            others = conn.execute(
                "SELECT task_id, status FROM tasks "
                "WHERE status IN ('queued', 'running', 'waiting_approval') AND task_id != ?",
                (wait_task_id,),
            ).fetchall()
        else:
            status = "none"
            all_notified = True
            others = conn.execute(
                "SELECT task_id, status FROM tasks WHERE status IN ('queued', 'running', 'waiting_approval')"
            ).fetchall()
        return status, all_notified, [(r[0], r[1]) for r in others]
    finally:
        conn.close()


def wait_for_tasks_ready(
    db_path: Path,
    wait_task_id: str | None,
    max_wait_sec: float,
    poll_sec: float,
    grace_sleep_sec: float,
    log,
    allow_interrupt_others: bool = False,
) -> bool:
    if not db_path.is_file():
        return True
    deadline = time.time() + max_wait_sec
    last_log = 0.0
    while time.time() < deadline:
        try:
            status, all_notified, others = inspect_task_and_others(db_path, wait_task_id)
        except Exception as exc:
            log(f"Waiting DB read error: {exc}")
            time.sleep(poll_sec)
            continue

        target_ready = (wait_task_id is None) or (
            status in ("done", "failed", "cancelled") and all_notified
        )
        blocking_others = [] if allow_interrupt_others else others
        if target_ready and not blocking_others:
            if allow_interrupt_others and others:
                log(
                    f"Target task ready (wait_task={wait_task_id}, status={status}, all_notified={all_notified}); "
                    f"proceeding with auto-resume handoff for other active tasks: {others}; "
                    f"sleeping {grace_sleep_sec:.1f}s for WS flush..."
                )
            else:
                log(
                    f"Tasks ready (wait_task={wait_task_id}, status={status}, all_notified={all_notified}); "
                    f"sleeping {grace_sleep_sec:.1f}s for WS flush..."
                )
            if grace_sleep_sec > 0:
                time.sleep(grace_sleep_sec)
            check_status, check_notified, check_others = inspect_task_and_others(db_path, wait_task_id)
            check_blocking = [] if allow_interrupt_others else check_others
            if not check_blocking and (wait_task_id is None or (check_status in ("done", "failed", "cancelled") and check_notified)):
                return True
            log("New activity during grace interval; continue waiting")

        now = time.time()
        if now - last_log >= 15.0:
            log(
                f"Waiting tasks: wait_task={wait_task_id} status={status} "
                f"all_notified={all_notified} others={others} "
                f"allow_interrupt_others={allow_interrupt_others}"
            )
            last_log = now
        time.sleep(poll_sec)

    log("ERROR: Timed out waiting for tasks completion; aborting restart")
    return False


def wait_until_stopped_and_released(
    tracked_pids: list[int],
    lock_path: Path,
    port: int,
    timeout_sec: float,
    poll_sec: float = 0.2,
    find_pids_fn=find_haro_desktop_pids,
    is_pid_alive_fn=is_pid_alive,
    is_lock_free_fn=is_lock_free,
    is_port_free_fn=is_tcp_port_free,
) -> bool:
    def check_once() -> bool:
        current = find_pids_fn()
        tracked_alive = [p for p in tracked_pids if is_pid_alive_fn(p)]
        return (
            not current
            and not tracked_alive
            and is_lock_free_fn(lock_path)
            and is_port_free_fn(port)
        )

    deadline = time.time() + timeout_sec
    while time.time() < deadline:
        if check_once():
            return True
        time.sleep(poll_sec)
    return check_once()


@contextmanager
def restart_handoff_lock(restart_lock_path: Path) -> Iterator[None]:
    restart_lock_path.parent.mkdir(parents=True, exist_ok=True)
    with restart_lock_path.open("a+b") as fh:
        fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(fh.fileno(), fcntl.LOCK_UN)


def fetch_local_state(port: int) -> dict | None:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(f"http://127.0.0.1:{port}/api/state", timeout=3.0) as resp:
            if resp.status != 200:
                return None
            return json.loads(resp.read().decode("utf-8"))
    except Exception:
        return None


def is_ls_address_reachable(addr: str, timeout: float = 0.2) -> bool:
    text = addr.strip()
    if ":" not in text:
        return False
    host, port_text = text.rsplit(":", 1)
    host = host.strip("[] ")
    try:
        port = int(port_text)
    except ValueError:
        return False
    if port <= 0 or port > 65535 or not host:
        return False
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except OSError:
        return False


def build_clean_open_env(
    base_env: Mapping[str, str] | None = None,
    ls_reachable_fn=is_ls_address_reachable,
) -> dict[str, str]:
    """Strip Antigravity worker-tool identity vars (and dead LS credentials) before `open -a`."""
    env = dict(os.environ if base_env is None else base_env)
    for key in SCRUBBED_WORKER_ENV_KEYS:
        env.pop(key, None)
    ls_addr = env.get("ANTIGRAVITY_LS_ADDRESS", "").strip()
    if ls_addr and not ls_reachable_fn(ls_addr):
        for key in STALE_LS_ENV_KEYS:
            env.pop(key, None)
    return env


def _expand_tilde_with_home(raw: str, home: Path) -> Path:
    trimmed = raw.strip()
    if trimmed == "~":
        return home
    if trimmed.startswith("~/"):
        return home / trimmed[2:]
    return Path(trimmed)


def is_vault_data_dir(data_dir: Path) -> bool:
    return (
        data_dir.name == "data"
        and (data_dir.parent / VAULT_MANIFEST_FILENAME).is_file()
    )


def resolve_active_vault_root(
    home: Path | None = None,
    env: Mapping[str, str] | None = None,
) -> Path | None:
    resolved_home = Path.home() if home is None else home
    env_map = os.environ if env is None else env
    for key in ("HARO_VAULT_ROOT", "HARO_HOME"):
        val = (env_map.get(key) or "").strip()
        if val:
            return _expand_tilde_with_home(val, resolved_home)

    for ptr_rel in (
        ".config/haro/vault.json",
        ".wecom-digital-employee-rs/vault-pointer.json",
    ):
        ptr_path = resolved_home / ptr_rel
        if ptr_path.is_file():
            try:
                payload = json.loads(ptr_path.read_text(encoding="utf-8"))
                raw_root = str(payload.get("vault_root") or "").strip()
                if raw_root:
                    candidate = _expand_tilde_with_home(raw_root, resolved_home)
                    if (
                        candidate.is_dir()
                        or (candidate / VAULT_MANIFEST_FILENAME).is_file()
                        or (candidate / "data").is_dir()
                    ):
                        return candidate
            except Exception:
                pass

    default_vault = resolved_home / "haro"
    if (default_vault / VAULT_MANIFEST_FILENAME).is_file():
        return default_vault
    return None


def resolve_runtime_dirs(
    vault_root: Path | None = None,
    data_dir: Path | None = None,
    cache_dir: Path | None = None,
    home: Path | None = None,
    env: Mapping[str, str] | None = None,
) -> tuple[Path, Path]:
    """Resolve `(data_dir, cache_dir)` supporting both portable vault layout and legacy `~/.wecom-digital-employee-rs`."""
    if vault_root is not None:
        return vault_root / "data", (cache_dir or (vault_root / "cache"))
    if data_dir is not None:
        if cache_dir is not None:
            return data_dir, cache_dir
        if is_vault_data_dir(data_dir):
            return data_dir, data_dir.parent / "cache"
        return data_dir, data_dir

    active_vault = resolve_active_vault_root(home=home, env=env)
    if active_vault is not None:
        return active_vault / "data", (cache_dir or (active_vault / "cache"))
    resolved_home = Path.home() if home is None else home
    legacy = resolved_home / ".wecom-digital-employee-rs"
    return legacy, (cache_dir or legacy)


def is_antigravity_sidecar_active(
    app_path: str,
    data_dir: Path,
    sidecar_run_sh: Path = DEFAULT_SIDECAR_RUN_SH,
) -> bool:
    """Return True when `/Applications/Haro.app` is supervised by Antigravity sidecar."""
    expected_data, _ = resolve_runtime_dirs()
    try:
        if Path(app_path).resolve() != Path(DEFAULT_APP_PATH).resolve():
            return False
        if (
            data_dir.resolve() != DEFAULT_DATA_DIR.resolve()
            and data_dir.resolve() != expected_data.resolve()
        ):
            return False
    except OSError:
        return False

    if not (sidecar_run_sh.is_file() and os.access(sidecar_run_sh, os.X_OK)):
        return False

    try:
        out = subprocess.check_output(
            ["ps", "-ax", "-o", "args="],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except subprocess.CalledProcessError:
        return False

    run_sh_str = str(sidecar_run_sh)
    for line in out.splitlines():
        if ("language_server" in line and "--enable_sidecars" in line) or (
            run_sh_str in line
        ):
            return True
    return False


def launch_open_app(app_path: str, log) -> bool:
    open_res = subprocess.run(
        ["open", "-a", app_path],
        env=build_clean_open_env(),
        check=False,
    )
    if open_res.returncode != 0:
        log(f"ERROR: `open -a {app_path}` exited with code {open_res.returncode}")
        return False
    return True


def wait_for_sidecar_relaunch(
    timeout_sec: float,
    poll_sec: float,
    find_pids_fn,
    fetch_state_fn,
    port: int,
) -> bool:
    """Wait for sidecar `run.sh` to relaunch Haro and serve `/api/state` after lock release."""
    deadline = time.time() + timeout_sec
    while time.time() < deadline:
        pids = find_pids_fn()
        if pids:
            payload = fetch_state_fn(port)
            if payload and payload.get("status_code") == 0:
                return True
        time.sleep(poll_sec)
    return bool(find_pids_fn())


def smooth_restart(
    data_dir: Path,
    app_path: str,
    port: int | None,
    wait_task_id: str | None,
    no_wait_tasks: bool,
    grace_sleep_sec: float,
    max_wait_sec: float,
    log,
    find_pids_fn=find_haro_desktop_pids,
    find_port_pids_fn=find_haro_port_listener_pids,
    is_pid_alive_fn=is_pid_alive,
    is_lock_free_fn=is_lock_free,
    is_port_free_fn=is_tcp_port_free,
    fetch_state_fn=fetch_local_state,
    sidecar_active_fn=None,
    launch_open_fn=None,
    sidecar_wait_sec: float = 8.0,
    api_probe_timeout_sec: float = 20.0,
    stabilize_sleep_sec: float = 1.5,
    cache_dir: Path | None = None,
    allow_interrupt_others: bool = False,
) -> int:
    resolved_data, resolved_cache = resolve_runtime_dirs(
        data_dir=data_dir, cache_dir=cache_dir
    )
    db_path = resolved_data / "state.db"
    lock_path = resolved_cache / "haro.lock"
    restart_lock_path = resolved_cache / "haro-restart.lock"
    resolved_port = port if port is not None else load_port_from_db(db_path, DEFAULT_PORT)

    log(
        f"Smooth restart watcher started (pid={os.getpid()}), "
        f"wait_task={wait_task_id}, port={resolved_port}, "
        f"allow_interrupt_others={allow_interrupt_others}"
    )

    if not no_wait_tasks:
        if not wait_for_tasks_ready(
            db_path=db_path,
            wait_task_id=wait_task_id,
            max_wait_sec=max_wait_sec,
            poll_sec=2.0,
            grace_sleep_sec=grace_sleep_sec,
            log=log,
            allow_interrupt_others=allow_interrupt_others,
        ):
            return 1

    prefer_sidecar = (
        sidecar_active_fn()
        if sidecar_active_fn is not None
        else is_antigravity_sidecar_active(app_path, data_dir)
    )
    do_open_app = (
        launch_open_fn
        if launch_open_fn is not None
        else (lambda p: launch_open_app(p, log))
    )

    with restart_handoff_lock(restart_lock_path):
        # 仅在进入锁准备停机前实时采集待停 PID，杜绝长等待期间 PID 复用误杀无关进程
        pids_to_stop = sorted(
            set(find_pids_fn()) | set(find_port_pids_fn(resolved_port))
        )
        for pid in pids_to_stop:
            try:
                os.kill(pid, signal.SIGTERM)
                log(f"Sent SIGTERM to old wecom-desktop pid={pid}")
            except ProcessLookupError:
                pass
            except Exception as exc:
                log(f"SIGTERM pid={pid} error: {exc}")

        released = wait_until_stopped_and_released(
            tracked_pids=pids_to_stop,
            lock_path=lock_path,
            port=resolved_port,
            timeout_sec=10.0,
            find_pids_fn=find_pids_fn,
            is_pid_alive_fn=is_pid_alive_fn,
            is_lock_free_fn=is_lock_free_fn,
            is_port_free_fn=is_port_free_fn,
        )
        if not released:
            remaining = sorted(
                set(find_pids_fn())
                | set(find_port_pids_fn(resolved_port))
                | {p for p in pids_to_stop if is_pid_alive_fn(p)}
            )
            for pid in remaining:
                try:
                    os.kill(pid, signal.SIGKILL)
                    log(f"Sent SIGKILL to stuck wecom-desktop pid={pid}")
                except ProcessLookupError:
                    pass
                except Exception as exc:
                    log(f"SIGKILL pid={pid} error: {exc}")
            released = wait_until_stopped_and_released(
                tracked_pids=remaining,
                lock_path=lock_path,
                port=resolved_port,
                timeout_sec=5.0,
                find_pids_fn=find_pids_fn,
                is_pid_alive_fn=is_pid_alive_fn,
                is_lock_free_fn=is_lock_free_fn,
                is_port_free_fn=is_port_free_fn,
            )

        if not released:
            log(
                f"ERROR: Old Haro process/lock/port still held "
                f"(pids={find_pids_fn()}, lock_free={is_lock_free_fn(lock_path)}, "
                f"port_free={is_port_free_fn(resolved_port)}); aborting relaunch"
            )
            return 1

        if not prefer_sidecar:
            log(
                f"Old Haro fully exited and released haro.lock + port {resolved_port}; launching {app_path}"
            )
            if not do_open_app(app_path):
                return 1
        else:
            log(
                f"Old Haro fully exited and released haro.lock + port {resolved_port}; "
                "handing off relaunch to Antigravity sidecar"
            )

    if prefer_sidecar:
        sidecar_ok = wait_for_sidecar_relaunch(
            timeout_sec=sidecar_wait_sec,
            poll_sec=0.25,
            find_pids_fn=find_pids_fn,
            fetch_state_fn=fetch_state_fn,
            port=resolved_port,
        )
        if not sidecar_ok:
            log(
                f"Sidecar did not relaunch within {sidecar_wait_sec:.1f}s; "
                f"falling back to clean `open -a {app_path}`"
            )
            with restart_handoff_lock(restart_lock_path):
                if (
                    not find_pids_fn()
                    and is_lock_free_fn(lock_path)
                    and is_port_free_fn(resolved_port)
                ):
                    if not do_open_app(app_path):
                        return 1

    api_ok = False
    wecom_online = False
    sessions_count = 0
    contacts_count = 0
    probe_until = time.time() + api_probe_timeout_sec
    while time.time() < probe_until:
        payload = fetch_state_fn(resolved_port)
        if payload and payload.get("status_code") == 0:
            api_ok = True
            data = payload.get("data") or {}
            channels = data.get("channels") or []
            wecom_online = any(
                c.get("kind") == "wecom" and c.get("online") is True for c in channels
            )
            sessions_count = len(data.get("sessions") or [])
            contacts_count = len(data.get("contacts") or [])
            if wecom_online:
                break
        time.sleep(0.8)

    # 短暂稳定后再查进程数，确认无双开冲突（排除短命 --probe-running 进程）
    if stabilize_sleep_sec > 0:
        time.sleep(stabilize_sleep_sec)
    new_pids = find_pids_fn()
    lsapp_desc = ""
    if new_pids and launch_open_fn is None:
        try:
            lsapp_desc = subprocess.check_output(
                ["lsappinfo", "info", "-only", "LSDisplayName", str(new_pids[0])],
                text=True,
            ).strip()
        except Exception:
            lsapp_desc = ""

    log(
        f"Restart check: api_ok={api_ok} wecom_online={wecom_online} "
        f"sessions={sessions_count} contacts={contacts_count} "
        f"new_pids={new_pids} single_instance_ok={len(new_pids) == 1} lsappinfo={lsapp_desc!r}"
    )
    return 0 if (api_ok and len(new_pids) == 1) else 1


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Smoothly restart /Applications/Haro.app")
    parser.add_argument("--wait-task", help="Target task_id to wait for delivery before restart")
    parser.add_argument("--no-wait-tasks", action="store_true", help="Skip waiting for DB tasks")
    parser.add_argument(
        "--allow-interrupt-others",
        action="store_true",
        help="Wait only for --wait-task and allow other queued/running tasks to auto-resume after restart",
    )
    parser.add_argument("--grace-sec", type=float, default=4.0, help="WS flush grace wait in seconds")
    parser.add_argument("--max-wait-sec", type=float, default=1800.0, help="Max wait timeout in seconds")
    parser.add_argument("--app-path", default=DEFAULT_APP_PATH, help="macOS .app bundle path")
    parser.add_argument("--port", type=int, default=None, help="Override local server port")
    parser.add_argument("--vault-root", default=None, help="Portable Haro vault root directory")
    parser.add_argument("--data-dir", default=None, help="Haro data directory override")
    parser.add_argument("--cache-dir", default=None, help="Haro runtime cache directory override")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    data_dir, cache_dir = resolve_runtime_dirs(
        vault_root=Path(args.vault_root).expanduser() if args.vault_root else None,
        data_dir=Path(args.data_dir).expanduser() if args.data_dir else None,
        cache_dir=Path(args.cache_dir).expanduser() if args.cache_dir else None,
    )
    log = make_logger(cache_dir / "last-restart.log")
    return smooth_restart(
        data_dir=data_dir,
        cache_dir=cache_dir,
        app_path=args.app_path,
        port=args.port,
        wait_task_id=args.wait_task,
        no_wait_tasks=args.no_wait_tasks,
        grace_sleep_sec=args.grace_sec,
        max_wait_sec=args.max_wait_sec,
        log=log,
        allow_interrupt_others=args.allow_interrupt_others,
    )


if __name__ == "__main__":
    sys.exit(main())

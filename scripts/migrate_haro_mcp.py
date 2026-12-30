"""Register one Haro MCP server, preserving unrelated configuration. Dry-run by default.

Run during the approved installation, after backup, with --home and --mcp-bin.
No credentials are printed. Legacy service/tool names remain accepted by haro-mcp.
"""
import argparse
import json
import os
from pathlib import Path
import re
import tomllib

PRIMARY = 'haro-hub'
LEGACY = 'wecom-hub'


def migrate_json(raw, binary):
    config = json.loads(raw or '{}')
    migrate_server_map(config.setdefault('mcpServers', {}), binary)
    preserve_disabled_alias(config)
    # Claude project-scoped registrations can coexist with the global map.
    # Only migrate maps that already own a hub entry; never register unrelated projects.
    for project in config.get('projects', {}).values():
        if isinstance(project, dict):
            preserve_disabled_alias(project)
            servers = project.get('mcpServers', {})
            if PRIMARY in servers or LEGACY in servers:
                migrate_server_map(servers, binary)
    return json.dumps(config, ensure_ascii=False, indent=2) + '\n'


def preserve_disabled_alias(scope):
    disabled = scope.get('disabledMcpServers')
    if isinstance(disabled, list) and LEGACY in disabled and PRIMARY not in disabled:
        disabled.append(PRIMARY)


def migrate_server_map(servers, binary):
    old = servers.pop(LEGACY, {})
    entry = servers.get(PRIMARY, old)
    entry['command'] = str(binary)
    entry.pop('url', None)
    if 'type' in entry:
        entry['type'] = 'stdio'
    entry.pop('transport', None)
    entry['args'] = []
    servers[PRIMARY] = entry


def migrate_toml(raw, binary):
    parsed = tomllib.loads(raw)
    servers = parsed.get('mcp_servers', {})
    chosen = PRIMARY if PRIMARY in servers else LEGACY
    lines, keep = [], True
    for line in raw.splitlines(keepends=True):
        match = re.match(r'^\s*\[\[?([^\]]+)\]\]?\s*(?:#.*)?$', line.rstrip())
        if match:
            parts = [p.strip().strip('"\'') for p in match[1].split('.')]
            owned = len(parts) >= 2 and parts[0] == 'mcp_servers' and parts[1] in (PRIMARY, LEGACY)
            keep = not owned
        if keep:
            lines.append(line)
    entry = dict(servers.get(chosen, {}))
    entry.update(command=str(binary), args=[])
    entry.pop('url', None)
    # JSON strings/arrays/bools are valid TOML values; nested environment tables
    # are emitted separately to preserve user-owned options without a dependency.
    def value(v):
        if isinstance(v, dict):
            return '{ ' + ', '.join(json.dumps(k) + ' = ' + value(x) for k, x in v.items()) + ' }'
        return json.dumps(v, ensure_ascii=False)
    out = ''.join(lines).rstrip() + '\n\n[mcp_servers.haro-hub]\n'
    out += ''.join(f'{json.dumps(k)} = {value(v)}\n' for k, v in entry.items())
    after = tomllib.loads(out)
    if LEGACY in after.get('mcp_servers', {}):
        raise ValueError('Unsupported dotted MCP keys; configuration left untouched')
    def unrelated(config):
        clean = dict(config)
        clean['mcp_servers'] = {k: v for k, v in config.get('mcp_servers', {}).items() if k not in (PRIMARY, LEGACY)}
        return clean
    if unrelated(parsed) != unrelated(after):
        raise ValueError('Migration would change unrelated configuration; left untouched')
    return out


def candidates(home):
    return [(home / '.gemini/config/mcp_config.json', migrate_json),
            (home / '.gemini/antigravity/mcp_config.json', migrate_json),
            (home / '.codex/config.toml', migrate_toml),
            (home / '.claude.json', migrate_json)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--home', type=Path, required=True)
    parser.add_argument('--mcp-bin', type=Path, required=True)
    parser.add_argument('--apply', action='store_true')
    args = parser.parse_args()
    if not args.mcp_bin.is_file():
        parser.error('MCP executable does not exist')
    prepared = []
    for path, migrate in candidates(args.home):
        if path.is_file():
            old = path.read_text(encoding='utf-8-sig')
            new = migrate(old, args.mcp_bin.resolve())
            if new != old:
                prepared.append((path, new))
    for path, new in prepared:
        print(('Updating ' if args.apply else 'Would update ') + str(path))
        if args.apply:
            tmp = path.with_name(path.name + '.haro-migration.tmp')
            created = False
            try:
                with tmp.open('x', encoding='utf-8', newline='\n') as handle:
                    created = True
                    handle.write(new)
                os.chmod(tmp, path.stat().st_mode)
                os.replace(tmp, path)
            finally:
                if created:
                    tmp.unlink(missing_ok=True)


if __name__ == '__main__':
    main()

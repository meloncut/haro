import json
import tomllib
import unittest
from migrate_haro_mcp import migrate_json, migrate_toml


class MigrationTests(unittest.TestCase):
    def test_array_tables_survive_and_dotted_legacy_keys_fail_closed(self):
        raw = '[mcp_servers.wecom-hub]\ncommand="old"\n[[unrelated.rules]]\nname="must survive"\n[profiles.default]\nmodel="keep"\n'
        result = tomllib.loads(migrate_toml(raw, 'new'))
        self.assertEqual(result['unrelated']['rules'][0]['name'], 'must survive')
        with self.assertRaises(ValueError):
            migrate_toml('mcp_servers.wecom-hub.command="old"\n', 'new')

    def test_http_entry_becomes_stdio_without_forcing_enable(self):
        result = json.loads(migrate_json('{"mcpServers":{"wecom-hub":{"type":"http","url":"old","disabled":true}}}', 'new'))
        entry = result['mcpServers']['haro-hub']
        self.assertEqual(entry['type'], 'stdio')
        self.assertNotIn('url', entry)
        self.assertTrue(entry['disabled'])
        self.assertFalse(tomllib.loads(migrate_toml('[mcp_servers.wecom-hub]\nenabled=false\n', 'new'))['mcp_servers']['haro-hub']['enabled'])

    def test_json_deduplicates_preserves_other_and_idempotent(self):
        raw = json.dumps({'mcpServers': {'wecom-hub': {'command': 'old'}, 'haro-hub': {'env': {'CUSTOM': 'kept'}}, 'other': {'command': 'keep'}}, 'projects': {}})
        result = migrate_json(raw, 'new.exe')
        parsed = json.loads(result)
        self.assertNotIn('wecom-hub', parsed['mcpServers'])
        self.assertEqual(parsed['mcpServers']['other']['command'], 'keep')
        self.assertEqual(parsed['mcpServers']['haro-hub']['env'], {'CUSTOM': 'kept'})
        self.assertEqual(result, migrate_json(result, 'new.exe'))

    def test_toml_nested_quoted_tables_and_duplicates(self):
        raw = 'model="keep"\n[mcp_servers."wecom-hub"]\ncommand="old"\n[mcp_servers."wecom-hub".env]\nCUSTOM="old"\n[mcp_servers.haro-hub]\ncommand="new"\n[mcp_servers.haro-hub.env]\nCUSTOM="kept"\n[mcp_servers.other]\ncommand="keep"\n'
        result = migrate_toml(raw, 'C:\\Haro\\haro-mcp.exe')
        parsed = tomllib.loads(result)
        self.assertNotIn('wecom-hub', parsed['mcp_servers'])
        self.assertEqual(parsed['model'], 'keep')
        self.assertEqual(parsed['mcp_servers']['other']['command'], 'keep')
        self.assertEqual(parsed['mcp_servers']['haro-hub']['env']['CUSTOM'], 'kept')
        self.assertEqual(result, migrate_toml(result, 'C:\\Haro\\haro-mcp.exe'))


if __name__ == '__main__':
    unittest.main()

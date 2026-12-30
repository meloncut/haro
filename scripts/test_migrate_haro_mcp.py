import json
import tomllib
import unittest
from migrate_haro_mcp import migrate_json, migrate_toml


class MigrationTests(unittest.TestCase):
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

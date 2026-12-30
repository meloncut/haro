import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import fs from 'node:fs';
import vm from 'node:vm';
const require = createRequire(import.meta.url);
const registry = require('../ui/channel-registry.js');
assert.equal(new Set(registry.entries.map(e => e.kind)).size, 7);
for (const entry of registry.entries) {
  assert.equal(registry.name(entry.kind), entry.name);
  assert.equal(registry.supported(entry.kind), entry.supported);
}
assert.equal(registry.normalizeTarget('slack', 'C123~1.002'), 'slack_C123~1.002');
assert.equal(registry.normalizeTarget('telegram', '-123'), 'tg_-123');
assert.equal(registry.normalizeTarget('kook', '-123'), '-123');
assert.equal(registry.shortLabel('', 'group:discord_123'), 'Discord');
const context = vm.createContext({});
vm.runInContext(fs.readFileSync(new URL('../ui/channel-registry.js', import.meta.url), 'utf8'), context);
vm.runInContext(fs.readFileSync(new URL('../ui/ui-helpers.js', import.meta.url), 'utf8'), context);
assert.equal(context.HaroUiHelpers.formatChannelShortLabel('tg', ''), 'Telegram');
const html = fs.readFileSync(new URL('../ui/index.html', import.meta.url), 'utf8');
assert.ok(html.indexOf('src="channel-registry.js"') < html.indexOf('src="ui-helpers.js"'));
console.log('Channel registry browser / Node contracts passed');

import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const h = createRequire(import.meta.url)('../ui/group-chat.js');
assert.deepEqual(h.modes(true), [['mention_only', '仅 @ 回复'], ['auto', '智能插话']]);
assert.equal(h.modes(false).length, 3);
assert.deepEqual(h.config({}), h.defaults);
assert.equal(h.config({hourly_limit:'0'}).hourly_limit,0);
assert.throws(()=>h.config({context_limit:21}));
assert.throws(()=>h.config({debounce_sec:''}));
assert.throws(()=>h.config({cooldown_sec:1.2}));
assert.throws(()=>h.config({gatekeeper_model:'bad;arg'}));
assert.throws(()=>h.config({role:'😀'.repeat(121)}));
assert.equal(h.canPullHistory({chat_type:'group',session_key:'group:kook_123'}),true);
for(const s of [{chat_type:'dm',session_key:'dm:kook_123'}, {chat_type:'group',session_key:'group:123'}, {chat_type:'group',session_key:'group:kook_123',is_virtual:true}]) assert.equal(h.canPullHistory(s),false);
console.log('Group chat UI tests passed');

for (const key of ['group:discord_123', 'group:slack_C123', 'group:slack_G123~1234.001']) assert.equal(h.canPullHistory({chat_type:'group',session_key:key}),true);
for (const key of ['group:tg_-100', 'group:slack_C123~bad', 'group:discord_bad']) assert.equal(h.canPullHistory({chat_type:'group',session_key:key}),false);
console.log('Overseas history capability tests passed');

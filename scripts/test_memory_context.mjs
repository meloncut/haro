import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import fs from 'node:fs';
import vm from 'node:vm';
const require=createRequire(import.meta.url);
const {selection,reviewPayload,parseLedger,reasons}=require('../ui/memory-context.js');
const old={id:'old',rev:7,status:'active',body:'original'};
const item={id:'candidate',rev:1,status:'candidate',body:'<img src=x onerror=alert(1)>',supersedes_id:'old'};
const items=[old,item,{id:'rejected',rev:2,status:'rejected'}];
const s=selection(items);
assert.equal(s.selected.size,0,'all candidates start unchecked');
s.toggle('old',true);s.toggle('rejected',true);s.toggle('missing',true);
assert.equal(s.selected.size,0,'only visible candidate IDs may be selected');
s.toggle('candidate',true);
assert.deepEqual(s.reviews(true),[{id:'candidate',expected_rev:1,accept:true,supersedes_rev:7}]);
assert.equal(s.reviews(false)[0].accept,false);
s.toggle('candidate',false);assert.equal(s.selected.size,0);
assert.equal(selection(items).selected.size,0,'refresh does not keep previous selection');
assert.equal(reviewPayload(item,[],true).supersedes_rev,null,'missing original must not invent a revision');
const parsed=parseLedger({turn_seq:3,decisions_json:JSON.stringify({memories:[{id:'m',score:4,reason:'selected'}],rules:[{reason:'needs_trust'}]})});
assert.equal(parsed.memories[0].score,4);assert.equal(reasons[parsed.rules[0].reason],'等待信任确认');
assert.ok(parseLedger({decisions_json:'invalid'}).decisions.error);
assert.deepEqual(parseLedger({decisions_json:'{}'}).memories,[]);
const js=fs.readFileSync(new URL('../ui/memory-context.js',import.meta.url),'utf8');
assert.ok(!js.includes('.innerHTML'),'originals and source metadata must be text nodes');
assert.ok(js.includes('box.checked = false'));
const html=fs.readFileSync(new URL('../ui/index.html',import.meta.url),'utf8');
assert.ok(html.includes('src="memory-context.js"'));
assert.ok(html.includes('id="context-accept-selected" type="button" class="btn btn-sm" disabled'));
assert.ok(html.indexOf('src="memory-context.js"')<html.indexOf('src="app.js"'));
const modeSelect=html.match(/<select\b[^>]*id="context-execution-mode"[^>]*>([\s\S]*?)<\/select>/);
assert.ok(modeSelect, 'execution mode selector exists');
assert.deepEqual([...modeSelect[1].matchAll(/<option value="([^"]*)">[^<]*<\/option>/g)].map(m=>m[1]), ['', 'read_only', 'normal', 'auto']);
assert.ok(!/<\/option\s+[^>]+>/.test(modeSelect[1]), 'closing option tags have no attributes');
// Exercise the real panel handlers with a minimal DOM and deterministic API.
class Element {
  constructor(tag='div') { this.tag=tag; this.children=[]; this.listeners={}; this.value=''; this.textContent=''; this.parentElement={}; }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children=children; }
  addEventListener(event, fn) { this.listeners[event]=fn; }
}
const elements=new Map([...html.matchAll(/id="(context-[^"]+)"/g)].map(m=>[m[1],new Element()]));
const events={};
const textOf=n=>n.textContent+n.children.map(textOf).join(' ');
const descendants=n=>[n,...n.children.flatMap(descendants)];
let requests=[];
const sandbox=vm.createContext({
  document:{getElementById:id=>elements.get(id),createElement:tag=>new Element(tag),addEventListener:(event,fn)=>{events[event]=fn;}},
  URLSearchParams,
  fetch:async url=>{
    requests.push(url);
    const data=url.includes('/rules?') ? {notice:'规则预览',rules:[
      {path:'USER_RULES.md',state:'oversized',trusted:false,sha256:'',body:''},
      {path:'AGENTS.md',state:'needs_trust',trusted:false,sha256:'abc',body:'valid rule'}
    ]} : {items:[
      {turn_seq:1,created_at:0,session_key:'session',total_tokens:123,decisions_json:JSON.stringify({soft_memory_budget:16640,rules:[{path:'USER_RULES.md',reason:'oversized'}]})},
      {turn_seq:2,created_at:0,session_key:'session',total_tokens:123,decisions_json:'{}'}
    ]};
    return {ok:true,json:async()=>({status_code:0,data})};
  }
});
vm.runInContext(js,sandbox);
events['haro:catalog-ready']({detail:{base:'',token:'test'}});
elements.get('context-cwd').value='workspace';
await elements.get('context-inspect-rules').listeners.click();
const cards=elements.get('context-rules').children.filter(n=>n.tag==='article');
assert.ok(textOf(cards[0]).includes('超限') && textOf(cards[0]).includes('2048') && textOf(cards[0]).includes('65536'));
assert.equal(descendants(cards[0]).filter(n=>n.tag==='button').length,0,'oversized rules cannot be trusted');
assert.equal(descendants(cards[1]).filter(n=>n.tag==='button').length,1,'valid rules remain reviewable');
await elements.get('context-refresh-ledger').listeners.click();
const ledger=elements.get('context-ledger').children;
assert.ok(textOf(ledger[0]).includes('超限'),'ledger shows why injection was skipped');
assert.ok(textOf(ledger[0]).includes('/ 16640'),'new ledger shows recorded budget');
assert.ok(textOf(ledger[1]).includes('/ 1200'),'old ledger retains its historical budget');
assert.equal(requests.length,2,'rendering must not send trust or review requests');
console.log('Memory context UI: 25 contracts passed');

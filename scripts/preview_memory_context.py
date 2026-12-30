"""Render real UI assets with in-memory sample data in a separate headless browser.

No Haro process, database, credentials, or installed application is accessed.
The index markup is served unchanged; app.js is replaced by a fixture bootstrap.
Usage: python scripts/preview_memory_context.py --output ../memory-preview.png
"""
import argparse
from http.server import ThreadingHTTPServer, SimpleHTTPRequestHandler
from pathlib import Path
import subprocess
import tempfile
import threading

FIXTURE = r'''
const samples = [
  {id:'sample-1',project_id:'haro',status:'candidate',rev:1,source_task_id:'task-317',body:'聊到哪个项目，就只参考那个项目的记忆。无法判断时先不带入，避免把不同项目的事情混在一起。'},
  {id:'sample-2',project_id:'haro',status:'candidate',rev:1,source_task_id:'task-317',body:'新的项目经验先问过我再记住。在对话里回复“记住”或“忽略”，就能处理刚才的建议。'},
  {id:'sample-3',project_id:'haro',status:'active',rev:2,body:'汇报改动时，先说用户能感受到的变化，再补充验证结果。'}
];
window.fetch = async (url, init={}) => {
  let data = {};
  if (url.includes('/user-rules')) data={body:'先说结论，再解释原因。\n遇到不确定的事直接告诉我，不要替我猜。\n已经说清楚的事，主动做完，不必反复确认。',sha256:'sample-hash',exists:true};
  else if (url.includes('/projects')) data={projects:[{id:'haro',name:'Haro 应用研发',pending_count:2,last_active:100},{id:'sand',name:'沙海之间',pending_count:0,last_active:80},{id:'space',name:'星野空间',pending_count:1,last_active:50}]};
  else if (url.includes('/memories?')) data={items:url.includes('haro')?samples:[],sources:[{task_id:'task-317',short_id:317,title:'重做无感识别与极简记忆界面'}]};
  else if (url.includes('/repos?')) data={repos:[{path:'/sample/haro'}]};
  else if (url.includes('/rules?')) data={rules:[{path:'/sample/haro/AGENTS.md',state:'needs_trust',trusted:false,sha256:'a'.repeat(64),body:'修改前先核对项目，完成后验证并说明结果。'}]};
  else if (url.includes('/ledger?')) data={items:[{created_at:1798626600000,decisions_json:JSON.stringify({project_name:'Haro 应用研发',memory_items:[samples[2]],memories:[{score:6,reason:'selected'}]})}]};
  return {ok:true,json:async()=>({status_code:0,data})};
};
document.querySelectorAll('.tab-panel').forEach(n=>n.classList.toggle('active',n.id==='tab-memory'));
document.querySelectorAll('.nav-item[data-tab]').forEach(n=>n.classList.toggle('active',n.dataset.tab==='memory'));
document.getElementById('main-content').className='content content--memory';
document.getElementById('brand-status-text').textContent='界面预览 · 样例数据';
document.getElementById('skills-list').textContent='暂无待审核技能';
document.dispatchEvent(new CustomEvent('haro:catalog-ready',{detail:{base:'',token:'sample-only'}}));
document.dispatchEvent(new CustomEvent('haro:tab-activated',{detail:{tab:'memory'}}));
'''

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--browser', type=Path, default=Path(r'C:\Program Files\Google\Chrome\Application\chrome.exe'))
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1] / 'ui'
    class Handler(SimpleHTTPRequestHandler):
        def __init__(self, *a, **kw):
            super().__init__(*a, directory=str(root), **kw)
        def do_GET(self):
            if self.path == '/app.js':
                content = FIXTURE.encode('utf-8')
                self.send_response(200)
                self.send_header('Content-Type', 'application/javascript; charset=utf-8')
                self.send_header('Content-Length', str(len(content)))
                self.end_headers()
                self.wfile.write(content)
            else:
                super().do_GET()
        def log_message(self, *a):
            pass
    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    output = args.output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    try:
        with tempfile.TemporaryDirectory(prefix='haro-preview-') as profile:
            result = subprocess.run([
                str(args.browser), '--headless=new', '--disable-gpu', '--hide-scrollbars',
                '--no-first-run', '--no-default-browser-check', '--disable-extensions',
                f'--user-data-dir={profile}', '--window-size=1360,1400', '--virtual-time-budget=2500',
                f'--screenshot={output}', f'http://127.0.0.1:{server.server_port}/index.html',
            ], capture_output=True, timeout=45)
            if result.returncode or not output.is_file():
                raise RuntimeError(result.stderr.decode('utf-8', errors='replace'))
        print(f'Browser screenshot saved: {output}')
    finally:
        server.shutdown()
        server.server_close()

if __name__ == '__main__':
    main()

"""Visual admin smoke on a new local DB using standard headless screenshots."""
import argparse
import json
import os
from pathlib import Path
import shutil
import sqlite3
import socket
import subprocess
import time
import urllib.request


def free_port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def main():
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--server',type=Path,required=True)
    ap.add_argument('--admin',type=Path,required=True)
    ap.add_argument('--out',type=Path,required=True)
    args=ap.parse_args()
    root=args.out.resolve(); root.mkdir(parents=True,exist_ok=False)
    (root/'wwwroot').mkdir(); shutil.copy2(args.admin,root/'wwwroot/index.html')
    shutil.copy2(args.server,root/'editor-helper-server.exe')
    data=root/'data';data.mkdir();(data/'catalog.json').write_text('{"resources":[]}')
    port=free_port(); cdp_port=free_port(); base=f'http://127.0.0.1:{port}'
    env={k:v for k,v in os.environ.items() if not k.startswith(('EDITORHELPER_','TELEGRAM_'))}
    env.update(ASPNETCORE_ENVIRONMENT='Development',EDITORHELPER_DATA_DIR=str(data),EDITORHELPER_LISTEN='127.0.0.1',EDITORHELPER_PORT=str(port),EDITORHELPER_ENABLE_DEV_LOGIN='true',EDITORHELPER_RATE_LIMITING='false',TELEGRAM_USE_POLLING='false',EDITORHELPER_AUTOIMPORT='false')
    def request(path,body=None,token=None,admin=None):
        headers={'Content-Type':'application/json'}
        if token:headers['Authorization']='Bearer '+token
        if admin:headers['X-Admin-Token']=admin
        req=urllib.request.Request(base+path,data=json.dumps(body).encode() if body is not None else None,headers=headers)
        with urllib.request.urlopen(req,timeout=5) as r:return json.load(r)
    chrome=None
    with (root/'server.log').open('wb') as log:
        server=subprocess.Popen([str(root/'editor-helper-server.exe')],cwd=root,env=env,stdout=log,stderr=log,creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            for attempt in range(100):
                try:request('/api/v1/health');break
                except OSError:time.sleep(.1)
            admin=(data/'admin-token.txt').read_text().strip()
            request('/api/v1/auth/dev/bootstrap-owner',{'displayName':'qa-owner'},admin=admin)
            def login(name):
                challenge=request('/api/v1/auth/dev/start',{'displayName':name})
                return request('/api/v1/auth/dev/complete',{'requestId':challenge['requestId'],'code':challenge['code']})
            owner=login('qa-owner'); target=login('qa-user')
            original=args.admin.read_text(encoding='utf-8')
            prefix='<script>sessionStorage.setItem("eh-admin-session",'+json.dumps(owner['token'])+');</script>'
            suffix="""<script>(async()=>{
              const until=async predicate=>{for(let i=0;i<100;i++){if(predicate())return;await new Promise(r=>setTimeout(r,25));}throw Error('Search did not update');};
              await new Promise(r=>setTimeout(r,500));await loadUsers();
              const field=document.getElementById('userSearch');field.value=' 1234567890123 ';
              document.getElementById('userSearchBtn').click();
              await until(()=>users.length===1&&String(users[0].telegramId)==='1234567890123');
              field.value='qa-owner';field.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true}));
              await until(()=>users.length===1&&users[0].displayName==='qa-owner');
              field.value='1234567890123';document.getElementById('userSearchBtn').click();
              await until(()=>users.length===1&&String(users[0].telegramId)==='1234567890123');
              await openUserAccess(users[0].id);
              document.getElementById('accessStatus').value='Banned';document.getElementById('accessReason').value='browser fixture only';
              await document.getElementById('saveUserAccess').onclick();
              if(users[0].status!=='Banned')throw Error('Ban failed');
              document.getElementById('accessStatus').value='Active';document.getElementById('accessReason').value='fixture reviewed';
              await document.getElementById('saveUserAccess').onclick();
              if(users[0].status!=='Active')throw Error('Unban failed');
              const d=document.getElementById('userAccessDialog').getBoundingClientRect();
              document.body.dataset.qa=(d.width>0&&d.left>=0&&d.right<=innerWidth&&d.top>=0&&d.bottom<=innerHeight&&Math.abs(d.left+d.width/2-document.documentElement.clientWidth/2)<2&&document.getElementById('accessSessions').textContent.length>0)?'PASS':'FAIL';
            })().catch(()=>document.body.dataset.qa='FAIL');</script>"""
            (root/'wwwroot/index.html').write_text(original.replace('<script>',prefix+'<script>',1)+suffix,encoding='utf-8')
            server.terminate();server.wait(10)
            with sqlite3.connect(data/'identity.db') as connection:
                connection.execute('UPDATE users SET telegram_id=? WHERE id=?',(1234567890123,target['user']['id']))
            server=subprocess.Popen([str(root/'editor-helper-server.exe')],cwd=root,env=env,stdout=log,stderr=log,creationflags=subprocess.CREATE_NO_WINDOW)
            time.sleep(.5)
            for width,height in [(1280,900),(900,700)]:
                png=root/f'admin-access-{width}.png'
                command=[r'C:\Program Files\Google\Chrome\Application\chrome.exe','--do-not-de-elevate','--headless=new','--disable-gpu',f'--user-data-dir={root / "chrome-profile"}',f'--window-size={width},{height}',f'--screenshot={png}','--dump-dom','--virtual-time-budget=5000',base+'/admin']
                # Standard headless screenshot; no debugging port or policy changes.
                result=subprocess.run(command,stdout=subprocess.PIPE,stderr=log,timeout=40,creationflags=subprocess.CREATE_NO_WINDOW)
                assert result.returncode==0 and png.exists(),'Headless screenshot unavailable'
                assert b'data-qa="PASS"' in result.stdout,'Admin dialog geometry or sessions check failed'
            (root/'result.json').write_text(json.dumps({'result':'PASS','fixtureOnly':True,'widths':[1280,900]}))
            print('ADMIN VISUAL QA: PASS',root)
        finally:
            server.terminate();server.wait(10)


if __name__=='__main__':main()

"""Loopback-only HTTP/SQLite benchmark with a fresh DB and development identity."""
import argparse
import ctypes
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import statistics
import subprocess
import time


def main():
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--server',type=Path,required=True)
    ap.add_argument('--out',type=Path,required=True)
    args=ap.parse_args()
    source=args.server.resolve(); root=args.out.resolve()
    root.mkdir(parents=True,exist_ok=False)
    app=root/'app'; app.mkdir(); data=root/'data'; data.mkdir()
    exe=app/'editor-helper-server.exe';shutil.copy2(source,exe)
    (data/'catalog.json').write_text('{"resources":[]}',encoding='utf-8')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
    env=dict(os.environ)
    for key in list(env):
        if key.startswith(('TELEGRAM_','EDITORHELPER_')): env.pop(key)
    env.update(ASPNETCORE_ENVIRONMENT='Development',EDITORHELPER_DATA_DIR=str(data),EDITORHELPER_LISTEN='127.0.0.1',EDITORHELPER_PORT=str(port),EDITORHELPER_ENABLE_DEV_LOGIN='true',EDITORHELPER_RATE_LIMITING='false',TELEGRAM_USE_POLLING='false',EDITORHELPER_AUTOIMPORT='false')
    with (root/'server.log').open('wb') as log:
        p=subprocess.Popen([str(exe)],cwd=root,env=env,stdout=log,stderr=log,creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            deadline=time.monotonic()+20
            while True:
                try:
                    conn=http.client.HTTPConnection('127.0.0.1',port,timeout=3)
                    conn.request('GET','/api/v1/health');r=conn.getresponse();r.read()
                    if r.status==200: break
                except OSError:
                    if time.monotonic()>deadline or p.poll() is not None: raise RuntimeError('Local fixture did not start')
                    time.sleep(.1)
            def request(method,path,body=None,token=None):
                headers={'content-type':'application/json'}
                if token:headers['authorization']='Bearer '+token
                conn.request(method,path,json.dumps(body) if body is not None else None,headers)
                r=conn.getresponse(); payload=r.read()
                if r.status!=200:raise RuntimeError(f'Fixture HTTP {r.status} on {path}')
                return json.loads(payload)
            start=request('POST','/api/v1/auth/dev/start',{'displayName':'performance-fixture'})
            token=request('POST','/api/v1/auth/dev/complete',{'requestId':start['requestId'],'code':start['code']})['token']
            results=[]
            for path,auth in [('/api/v1/catalog',None),('/api/v1/auth/session',token)]:
                for _ in range(30):request('GET',path,token=auth)
                samples=[]
                for _ in range(200):
                    t=time.perf_counter();request('GET',path,token=auth);samples.append((time.perf_counter()-t)*1000)
                ordered=sorted(samples)
                results.append(dict(route=path,count=len(samples),p50_ms=statistics.median(samples),p95_ms=ordered[int(.95*(len(ordered)-1))],max_ms=max(samples)))
            result=dict(serverSha256=hashlib.sha256(source.read_bytes()).hexdigest(),loopbackOnly=True,freshDevelopmentDatabase=True,rateLimiting=False,resources=0,results=results)
            (root/'metrics.json').write_text(json.dumps(result,indent=2),encoding='utf-8')
            print('METRICS:',root/'metrics.json')
        finally:
            p.terminate()
            try:p.wait(10)
            except subprocess.TimeoutExpired:p.kill();p.wait()


if __name__=='__main__':main()

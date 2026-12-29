#!/usr/bin/env python3
"""A real Swift node and tool with these, on this machine alone: keys of both
kinds, payments, settings and stops, each way.
Usage: swift-interop.py DIRECTORY_OF_THE_SWIFT_PROGRAMS [NODE_BINARY]"""
import json,os,pathlib,socket,subprocess,tempfile,time,sys
HERE=pathlib.Path(__file__).resolve().parents[1]
RC,SC=HERE/'target/debug/lattice',pathlib.Path(sys.argv[1]).resolve()/'lattice'
RN=pathlib.Path(sys.argv[2] if len(sys.argv)>2 else HERE.parent/'lattice-node-rs/target/debug/lattice-node').resolve()
def ports(n):
    h=[socket.socket() for _ in range(n)]
    for s in h:s.bind(('127.0.0.1',0))
    p=[s.getsockname()[1] for s in h]
    for s in h:s.close()
    return p
def run(tool,*w,ok=True,t=90):
    r=subprocess.run([tool,*map(str,w)],capture_output=True,text=True,timeout=t)
    if ok is not None and (r.returncode==0)!=ok: raise SystemExit(f'FAIL {tool.parent.parent.name}/{w}: {r.returncode}\n{r.stdout}\n{r.stderr}')
    return r.stdout+('' if ok else r.stderr)
bad=[]
def check(name,ok,why=''):
    print(('ok   ' if ok else 'FAIL ')+name,'' if ok else str(why)[:700],flush=True)
    if not ok:bad.append(name)
def wait(name,f,s=40):
    end=time.time()+s;last=None
    while time.time()<end:
        try:
            last=f()
            if last:check(name,True);return last
        except (SystemExit,Exception) as e:last=e
        time.sleep(.1)
    check(name,False,last)
def api(root,path):
    return json.loads(run(RC,'--root',root,'rpc',path))
tip=lambda r:api(r,'/api/block/latest')
bal=lambda r,a:int(api(r,f'/api/state/account/{a}').get('balance') or 0)
held=tempfile.TemporaryDirectory(prefix='lattice-interop-');base=pathlib.Path(held.name);R,W=base/'rust',base/'swift'
l1,r1,l2,r2=ports(4);procs=[]
try:
    made=json.loads(run(RC,'--root',R,'init','--listen',l1,'--rpc-port',r1,'--no-default-peers'))
    run(RC,'--root',R,'config','set','webSocket=0')
    run(SC,'init','--root',W)
    (W/'lattice.json').write_text(json.dumps({'listen':l2,'rpc':r2,'webSocket':0,'peers':{'Nexus':[made['peerString'].replace('<this-host>','127.0.0.1')]}}))
    # keys, both ways
    K={}
    for maker,n in((RC,'r'),(SC,'s')):
        for ty in('ed25519','slh-dsa-sha2-128s'):
            f=base/f'{n}-{ty[:3]}';out=run(maker,'key','generate','--out',f,'--type',ty)
            K[f.name]=(f,json.loads(f.read_text())['address'])
            shown=json.loads(run(RC,'key','show','--key',f));check(f'{f.name} loads in Rust with its address',shown['address']==K[f.name][1])
    def up(tool,root,*x):
        p=subprocess.Popen([tool,'--root',root,'up',*x] if tool==RC else [tool,'up','--root',root],stdout=open(root/'out.log','a'),stderr=subprocess.STDOUT);procs.append(p);return p
    pr=up(RC,R,'--node-binary',RN);ps=up(SC,W)
    wait('rust node answers',lambda:run(RC,'--root',R,'status'));wait('swift node answers the rust tool',lambda:run(RC,'--root',W,'status'))
    check('swift tool: status of rust node','Nexus' in run(SC,'status','--root',R))
    def mine(root,n=1,to='r-ed2'):
        (base/'m.json').write_text(json.dumps({'batchSize':1000,'recipients':{'Nexus':K[to][1]}}))
        end=time.time()+30
        while n:
            # A node that starts, or executes a block, gives no work yet.
            r=subprocess.run([RC,'--root',root,'mine','run','--once','--config',base/'m.json'],capture_output=True,text=True,timeout=90)
            if r.returncode==0:n-=1;continue
            if 'backoff' not in r.stdout or time.time()>end:raise SystemExit(f'mining failed: {r.stdout}{r.stderr}')
            time.sleep(.2)
    same=lambda:tip(R)['hash']==tip(W)['hash']
    mine(R,4);h=int(tip(R)['height']);check('rust miner on rust node',h>=3,h)
    wait('swift node follows rust blocks',same)
    mine(W,2);wait('rust node follows blocks of the swift node',lambda:same() and int(tip(R)['height'])>h)
    # every signer tool x key x node
    fund=[K['s-ed2'][1],K['r-slh'][1],K['s-slh'][1]]
    for a in fund:
        run(RC,'--root',R,'tx','--key',K['r-ed2'][0],'send','--to',a,'--amount',100);mine(R)
    wait('funded alike on both',lambda:same() and all(bal(R,a)==bal(W,a)==100 for a in fund))
    to=K['r-ed2'][1]
    i=0
    for tool,tn in((RC,'rust tool'),(SC,'swift tool')):
        for node,nn in((R,'rust node'),(W,'swift node')):
            for k in('r-slh','s-slh','s-ed2'):
                i+=1;before=bal(R,K[k][1]);name=f'{tn} signs with {k} at the {nn}, mined at the other'
                if tool==RC:run(RC,'--root',node,'tx','--key',K[k][0],'send','--to',to,'--amount',i)
                else:run(SC,'tx','send','--root',node,'--chain','Nexus','--key',K[k][0],'--to',to,'--amount',i)
                other=W if node==R else R
                if not wait(name+': pooled',lambda:api(other,'/api/mempool').get('transactions')):continue
                mine(other)
                wait(name+': paid',lambda:same() and bal(R,K[k][1])==bal(W,K[k][1])==before-i-1)
    # settings, tokens, logs crosswise
    for tool,root,n in((SC,R,'swift tool, rust node'),(RC,W,'rust tool, swift node')):
        g=lambda *w:run(tool,'--root',root,*w) if tool==RC else run(tool,*w[:2] if w[0] in('config','tokens') else w[:1],'--root',root,*(w[2:] if w[0] in('config','tokens') else w[1:]))
        for w in(('config','set','minRelayFee=3'),('config','get','minRelayFee'),('config','unset','minRelayFee'),('logs',),('status',),('identity',),('config','get')):
            r=None
            try:r=g(*w);check(f'{n}: {" ".join(w)}',w[-1]!='minRelayFee' or w[1]!='get' or r is not None,r)
            except SystemExit as e:check(f'{n}: {" ".join(w)}',False,e)
    # each stopped by the other's tool; then each node opens... its own files again
    run(SC,'down','--root',R);check('swift tool stops rust node',pr.wait(30)==0,pr.returncode)
    run(RC,'--root',W,'down');check('rust tool stops swift node',ps.wait(30)==0,ps.returncode)
    pr=up(RC,R,'--node-binary',RN);ps=up(SC,W)
    wait('both come back on the same block',same)
finally:
    for p in procs:
        if p.poll() is None:p.terminate()
    for p in procs:
        try:p.wait(20)
        except Exception:p.kill()
sys.exit(f'failed: {bad}' if bad else 0)

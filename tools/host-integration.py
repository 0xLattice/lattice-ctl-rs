#!/usr/bin/env python3
"""Runs the real tool and real nodes, on this machine alone: a host from init
to wipe, the node behind something that starts it again, another machine's
token, child chains and mining. Usage: host-integration.py [NODE_BINARY]"""
import http.server, json, os, pathlib, signal, socket, subprocess, sys, tempfile, threading, time
HERE = pathlib.Path(__file__).resolve().parents[1]
CTL = HERE/'target/debug/lattice'
NODE = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else HERE.parent/'lattice-node-rs/target/debug/lattice-node').resolve()
def ports(count):
    held = [socket.socket() for _ in range(count)]
    for s in held: s.bind(('127.0.0.1', 0))
    found = [s.getsockname()[1] for s in held]
    for s in held: s.close()
    return found
# Whatever a proxy the environment names were asked for would fail.
os.environ.update({name: 'http://127.0.0.1:9' for name in ('http_proxy', 'HTTP_PROXY', 'all_proxy', 'ALL_PROXY')})
class Greedy(http.server.BaseHTTPRequestHandler):
    """A node that names a fee as high as an account may hold, and steers a terminal."""
    asked = []
    def log_message(self, *_): pass
    def do_POST(self): self.asked.append(self.path); self.do_GET()
    def do_GET(self):
        body = b'log \x1b[2J' if self.path.startswith('/logs') else json.dumps({'nonce': '0', 'minRelayFee': 9*10**18, 'transactions': [], 'x': '\x9b2J'}, ensure_ascii=False).encode()
        self.send_response(200); self.end_headers(); self.wfile.write(body)
class Host:
    """A root, and something that runs its node as a service manager would."""
    def __init__(self, root): self.root, self.exits, self.process, self.thread = root, [], None, None
    def lattice(self, *words, ok=True, root=True):
        r = subprocess.run([CTL, *(['--root', self.root] if root else []), *map(str, words)], capture_output=True, text=True, timeout=240)
        assert (r.returncode == 0) == ok, (words, r.returncode, r.stdout, r.stderr)
        return r.stdout if ok else r.stderr
    def json(self, *words): return json.loads(self.lattice(*words))
    def up(self):
        def keep():
            while True:
                self.process = subprocess.Popen([CTL, '--root', self.root, 'up', '--node-binary', NODE], stdout=subprocess.DEVNULL, stderr=open(self.root/'node.log', 'a'))
                self.exits.append(self.process.wait())
                if self.exits[-1] != 75: return
        self.thread = threading.Thread(target=keep, daemon=True); self.thread.start()
        until = time.time()+30
        while not (self.root/'chains/Nexus/.rpc-address').exists():
            assert time.time() < until and self.thread.is_alive(), (self.root/'node.log').read_text(); time.sleep(.05)
def height(host, chain='Nexus'): return int(host.json('status', '--json')['chains'][chain].get('height') or -1)
def main():
    with tempfile.TemporaryDirectory(prefix='lattice-host-') as directory:
        base = pathlib.Path(directory); root = base/'host'; host = Host(root)
        listen, rpc, operator, listen2, rpc2 = ports(5); other = Host(base/'other')
        host.lattice('init', '--peer', 'invalid', ok=False); assert not root.exists()
        made = host.json('init', '--listen', listen, '--rpc-port', rpc, '--no-default-peers')
        assert host.json('identity') == made and made['peerString'].endswith(f'@<this-host>:{listen}')
        host.lattice('init', ok=False)
        assert (root/'identity/Nexus.key').stat().st_mode & 0o77 == 0
        # Stopped: the files are changed.
        host.lattice('config', 'set', 'webSocket=0', 'minRelayFee=2')
        assert host.json('config', 'get', 'minRelayFee') == 2
        assert 'peer x for Nexus' in host.lattice('config', 'set', 'peers.Nexus=["x"]', ok=False)
        assert host.json('config', 'get', '--fragment', 'operator') == {'webSocket': 0, 'minRelayFee': 2}, 'a refused change wrote nothing'
        host.lattice('child', 'create', 'Nexus/Early', '--block-time', 1000)
        # At once: each waits for the other's lock, and none is lost.
        many = [subprocess.Popen([CTL, '--root', root, 'child', 'host', f'Nexus/M{i}'], stdout=subprocess.DEVNULL) for i in range(12)]
        assert not any(p.wait(60) for p in many)
        assert {f'Nexus/M{i}' for i in range(12)} < set(host.json('config', 'get', 'hostedChains'))
        for i in range(12): host.lattice('child', 'unhost', f'Nexus/M{i}')
        (root/'broken.json').write_text('x')
        host.lattice('config', 'set', f'operatorListen=127.0.0.1:{operator}', 'operatorTokens=broken.json', ok=False)
        assert 'not running' in host.lattice('status') and 'not running' in host.lattice('down')
        host.lattice('restart', ok=False)
        host.up()
        try:
            assert set(host.json('status', '--json')['chains']) == {'Nexus', 'Nexus/Early'}
            assert host.json('rpc', '/api/fees')['minRelayFee'] in (2, '2')
            # Running: hosted at once, or at a restart.
            assert 'Nexus/Alpha: created' in host.lattice('child', 'create', 'Nexus/Alpha', '--reward', 7)
            assert 'before' in host.lattice('child', 'create', 'Nexus/Alpha', '--reward', 7)
            host.lattice('child', 'create', 'Nexus/Alpha', '--reward', 8, ok=False)
            host.lattice('child', 'host', 'Nexus/Mid/Leaf')
            assert 'hosted for Nexus/Mid/Leaf' in host.lattice('child', 'unhost', 'Nexus/Mid', ok=False)
            host.lattice('child', 'unhost', 'Nexus/Mid/Leaf')
            assert set(host.json('status', '--json')['chains']) == {'Nexus', 'Nexus/Early', 'Nexus/Alpha'}
            assert 'minRelayFee' in host.lattice('config', 'set', 'minRelayFee=3')
            assert 'waiting for a restart' in host.lattice('status')
            (base/'deploy.json').write_text(json.dumps({'operatorListen': f'127.0.0.1:{operator}', 'operatorTokens': 'tokens.json'}))
            host.lattice('apply', '--fragment', 'deploy', '-f', base/'deploy.json')
            host.lattice('restart')
            assert host.exits == [75] and 'for a restart' not in host.lattice('status'), (host.exits, host.lattice('status'))
            assert host.json('rpc', '/api/fees')['minRelayFee'] in (3, '3')
            assert 'lattice-node' in host.lattice('logs')
            # Another machine: a token, and no root.
            token = base/'token'
            host.lattice('tokens', 'create', 'desk', '--role', 'admin', '--out', token); assert token.stat().st_mode & 0o77 == 0
            host.lattice('tokens', 'create', 'desk2', '--role', 'admin', '--out', token, ok=False)
            assert [t['name'] for t in host.json('tokens', 'list')] == ['desk']
            away = Host(base/'nowhere'); there = ['--node', f'http://127.0.0.1:{operator}', '--token-file', token]
            assert 'Nexus/Alpha' in away.lattice(*there, 'status', root=False)
            away.lattice(*there, 'config', 'set', 'announceLifetime=60', root=False)
            assert json.loads(away.lattice(*there, 'config', 'get', 'announceLifetime', root=False)) == 60
            assert 'in the clear' in away.lattice('--node', 'http://8.8.8.8:1', '--token-file', token, 'status', root=False, ok=False)
            tokens = json.loads((root/'tokens.json').read_text()); (root/'tokens.json').write_text(json.dumps(tokens + [{**tokens[0], 'name': 'a@b+c', 'sha256': '1'*64}]))
            host.lattice('restart'); host.lattice('tokens', 'revoke', 'a@b+c'); host.lattice('tokens', 'create', '..', '--role', 'read', ok=False)
            assert [t['name'] for t in host.json('tokens', 'list')] == ['desk']
            # Not a host's directory: nothing is left in it.
            (base/'empty').mkdir(); Host(base/'empty').lattice('config', 'set', 'minRelayFee=1', ok=False); assert not list((base/'empty').iterdir())
            greedy = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Greedy); threading.Thread(target=greedy.serve_forever, daemon=True).start()
            away.lattice('key', 'generate', '--out', base/'spare', root=False); there2 = ['--node', f'http://127.0.0.1:{greedy.server_port}', '--token-file', token]
            assert '--fee' in away.lattice(*there2, 'tx', '--key', base/'spare', 'send', '--to', 'x', '--amount', 1, root=False, ok=False) and not Greedy.asked
            for said in (away.lattice(*there2, 'logs', root=False), away.lattice(*there2, 'rpc', '/x', root=False)): assert '\x1b' not in said and '\x9b' not in said
            assert 'lattice' in host.lattice('rpc', '/metrics')
            # Mining here and there; settings read again; a restart outlived.
            address = host.json('key', 'generate', '--out', base/'wallet')['address']
            (root/'miner.json').write_text(json.dumps({'batchSize': 1000, 'minBlockIntervalSeconds': 1}))
            # What another run, user or tool left there.
            for left in ('', '{"pid":1', json.dumps({'pid': 1+os.getppid(), 'birth': '1:1', 'executable': '/x'}), '1 launchd'):
                (root/'run/mine.pid').write_text(left); assert 'not running' in host.lattice('mine', 'stop')
            sleeper = subprocess.Popen(['sleep', '60']); beside = root/'run/mine-coordinator.pid'; beside.write_text(f'{sleeper.pid} sleep')
            assert str(sleeper.pid) in host.lattice('mine', 'start', ok=False) and host.json('mine', 'status')['running']
            sleeper.kill(); sleeper.wait()
            assert not host.json('mine', 'status')['running']
            started = host.json('mine', 'start'); host.lattice('mine', 'start', ok=False)
            assert host.json('mine', 'status')['running']
            until = time.time()+60
            while height(host) < 1 or height(host, 'Nexus/Alpha') < 0: assert time.time() < until, host.lattice('logs', '--miner'); time.sleep(.2)
            (root/'miner.json').write_text(json.dumps({'batchSize': 1000, 'minBlockIntervalSeconds': 1, 'recipients': {'Nexus': address}}))
            host.lattice('restart'); before = height(host); until = time.time()+60
            def nonce():
                r = subprocess.run([CTL, '--root', root, 'rpc', f'/api/state/account/{address}'], capture_output=True, text=True); return r.returncode == 0 and int(json.loads(r.stdout).get('balance') or 0) > 100
            while not nonce(): assert time.time() < until, host.lattice('logs', '--miner'); time.sleep(.2)
            assert height(host) > before and 'mineSettings' in host.lattice('logs', '--miner')
            assert 'stopped' in host.lattice('mine', 'stop') and 'not running' in host.lattice('mine', 'stop')
            try: os.kill(started['pid'], 0); raise SystemExit('the miner still runs')
            except ProcessLookupError: pass
            sent = host.json('tx', '--key', base/'wallet', 'send', '--to', address, '--amount', 1)
            assert 'waiting' in host.lattice('tx', '--key', base/'wallet', 'send', '--to', address, '--amount', 1, ok=False)
            (base/'miner.json').write_text(json.dumps({'batchSize': 1000}))
            pool = lambda: host.json('rpc', '/api/mempool')['transactions']
            assert sent['transactionCID'] in pool()
            until = time.time()+60
            while pool(): assert time.time() < until; subprocess.run([CTL, '--root', base/'nowhere', *there, 'mine', 'run', '--once', '--config', base/'miner.json'], capture_output=True, timeout=60)
            # A hash-based key is paid like any other, and spends.
            quantum = host.json('key', 'generate', '--out', base/'quantum', '--type', 'slh-dsa-sha2-128s')['address']
            def mined():
                until = time.time()+60
                while pool(): assert time.time() < until; subprocess.run([CTL, '--root', base/'nowhere', *there, 'mine', 'run', '--once', '--config', base/'miner.json'], capture_output=True, timeout=60)
            held = lambda: int(json.loads(host.lattice('rpc', f'/api/state/account/{quantum}'))['balance'])
            host.lattice('tx', '--key', base/'wallet', 'send', '--to', quantum, '--amount', 50); mined(); assert held() == 50
            host.lattice('tx', '--key', base/'quantum', 'send', '--to', address, '--amount', 20, '--fee', 5); mined(); assert held() == 25
            # Elsewhere, with a token for no more than a commit needs.
            routes = ['GET /health', 'GET /api/fees', 'GET /api/mempool', 'GET /api/transaction/{cid}', 'GET /api/state/account/{addr}', 'POST /transactions', 'POST /child-blocks', 'POST /child-blocks/build', 'GET /child-blocks/commitment']
            host.lattice('tokens', 'create', 'author', *[w for r in routes for w in ('--route', r)], '--out', base/'author')
            # A child's block carried by its parent's: cut short, across a restart, with what was signed.
            # The miner is one that does not host the child: one that does carries its own block of it.
            other.lattice('init', '--listen', listen2, '--rpc-port', rpc2, '--peer', made['peerString'].replace('<this-host>', '127.0.0.1'))
            (other.root/'miner.json').write_text(json.dumps({'batchSize': 1000})); other.lattice('config', 'set', 'webSocket=0'); other.up()
            until = time.time()+60
            while height(other) != height(host): assert time.time() < until, other.lattice('status'); time.sleep(.2)
            journal = root/'run/child-Nexus%2FAlpha.json'
            commit = lambda: subprocess.Popen([CTL, '--root', root, '--node', f'http://127.0.0.1:{operator}', '--token-file', base/'author', 'child', 'commit', 'Nexus/Alpha', '--key', base/'wallet', '--poll-ms', '100', '--timeout-seconds', '60'], stdout=open(base/'commit.log', 'a'), stderr=subprocess.STDOUT)
            first = commit(); until = time.time()+30
            while not (journal.exists() and json.loads(journal.read_text())['accepted']): assert time.time() < until, (base/'commit.log').read_text(); time.sleep(.05)
            first.terminate(); assert first.wait(10) == 0
            signed = json.loads(journal.read_text())['prepared']; host.lattice('restart')
            second = commit(); time.sleep(1); assert json.loads(journal.read_text())['prepared'] == signed
            while second.poll() is None: subprocess.run([CTL, '--root', other.root, 'mine', 'run', '--once'], capture_output=True, timeout=60); time.sleep(.5)
            assert second.returncode == 0, (base/'commit.log').read_text()
            done = json.loads(journal.read_text()); assert done['done'] and done['prepared'] == signed
            # Gone, then nothing left but what is kept.
            host.lattice('tokens', 'revoke', 'desk'); assert '401' in away.lattice(*there, 'config', 'get', root=False, ok=False)
            other.lattice('down') # or it gives the wiped node its blocks back
            assert 'back' in host.lattice('wipe') and height(host) < 1 and host.json('identity') == made
            assert host.lattice('down').strip() == 'stopped'
            host.thread.join(20); assert host.exits == [75, 75, 75, 75, 75, 0], host.exits
            assert not (root/'chains/Nexus/.rpc-address').exists()
            host.lattice('wipe'); assert not list((root/'chains/Nexus').glob('*.db'))
            assert '<string>up</string>' in host.lattice('emit-launchd') and 'mine run' in host.lattice('emit-systemd')
            print('passed')
        finally:
            subprocess.run([CTL, '--root', root, 'mine', 'stop'], capture_output=True)
            for one in (host, other):
                if one.process and one.process.poll() is None: one.process.send_signal(signal.SIGTERM); one.process.wait(20)
main()

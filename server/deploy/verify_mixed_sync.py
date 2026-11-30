"""Exercise two isolated desktop clients against real v8, v9 and v10 service executables."""
import argparse
from contextlib import ExitStack, closing
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import tempfile
import time
import urllib.request

TOKEN = "isolated-mixed-version-test-token"


def endpoint():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{sock.getsockname()[1]}"


def api(url, data=None):
    request = urllib.request.Request(url, None if data is None else json.dumps(data).encode(),
                                     {"Content-Type": "application/json", "Authorization": "Bearer " + TOKEN})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def launch(stack, binary, db, local, home):
    bind = endpoint()
    args = [str(binary), "--bind", bind, "--db", str(db)]
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home), APPDATA=str(home),
               XDG_CONFIG_HOME=str(home), XDG_DATA_HOME=str(home), HARNESS_SCOPE_TOKEN=TOKEN)
    proc = subprocess.Popen(args + (["--local"] if local else []), env=env, stdout=subprocess.DEVNULL)
    def stop():
        proc.terminate()
        try:
            proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    stack.callback(stop)
    base = "http://" + bind
    for _ in range(200):
        if proc.poll() is not None:
            raise RuntimeError(f"Fixture service exited with {proc.returncode}")
        try:
            return base, api(base + ("/api/health" if local else "/health"))
        except OSError:
            time.sleep(.05)
    raise TimeoutError("Fixture service did not start")


def seed(path, device, server, schema):
    with closing(sqlite3.connect(path)) as db:
        db.executescript(schema)
        config = dict(deviceName=device, sources=[dict(id="offline",harness="claude",root=str(path.parent/"absent"),enabled=False)],
                      serverUrl=server,serverToken=TOKEN,allowHttp=True,scanIntervalSeconds=86400,timezone="UTC",
                      language="en",theme="light",modelsDevSync={"autoSyncEnabled":False})
        db.executemany("INSERT INTO meta VALUES(?,?)", [(k,json.dumps(v)) for k,v in {"device_id":device,"config":config}.items()])
        cost = dict(amountUsd="1.25",method="reported",priceSource="test",pricingModel=None,pricedAt=0,ruleVersion="fixture",snapshot=None)
        for i in range(202):
            rec = dict(deviceId=device,id=f"fixture-{i}",harness="codex",parserVersion="fixture",
                       occurredAt=1770000000+i,model="fixture",grain="event",count=1,
                       tokens=dict(input=100,output=60,cacheRead=0,cacheWrite=0),cost=cost,
                       recordSource="session",revision=1,deleted=i==201)
            raw=json.dumps(rec,separators=(",",":"))
            db.execute("INSERT INTO records VALUES(?,?,1,?,'fixture')",(device,rec["id"],raw))
            db.execute("INSERT INTO outbox VALUES(?,1,?)",(rec["id"],raw))
        db.commit()


def check(server_version, client_version, binaries, schema):
    with tempfile.TemporaryDirectory(prefix="mixed-sync-") as temp, ExitStack() as stack:
        root=Path(temp)
        server,health=launch(stack,binaries[server_version],root/"server.db",False,root)
        if (health["schemaVersion"],health["protocolVersion"])!=(server_version,4):
            raise ValueError("Wrong server build")
        clients=[]
        for device in ("client-a","client-b"):
            path=root/(device+".db")
            seed(path,device,server,schema)
            base,_=launch(stack,binaries[client_version],path,True,root)
            clients.append((base,path))
        for _ in range(2):
            for base,_ in clients:
                api(base+"/api/command", {"name":"sync","args":{}})
        for _,path in clients:
            with closing(sqlite3.connect(path.resolve().as_uri()+"?mode=ro",uri=True)) as db:
                queue, mirror = ("pending_usage", "mirror_facts") if client_version == 10 else ("outbox", "remote_records")
                if (db.execute("pragma user_version").fetchone()[0] != client_version
                    or db.execute(f"select count(*) from {queue}").fetchone()[0] != 0
                    or db.execute(f"select count(*) from {mirror}").fetchone()[0] != 202):
                    raise ValueError("Mixed-version client did not converge")
        with closing(sqlite3.connect(root/"server.db")) as db:
            result=db.execute("select count(*),sum(json_extract(payload,'$.deleted')),count(distinct device_id) from server_records").fetchone()
            if result!=(404,2,2):
                raise ValueError("Server facts/tombstones differed")
        print(f"server v{server_version}, two v{client_version} clients: 404 revisions including 2 tombstones",flush=True)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    for version in (8,9,10):
        parser.add_argument(f"--v{version}",type=Path,required=True)
    args=parser.parse_args()
    binaries={v:getattr(args,f"v{v}").resolve() for v in (8,9,10)}
    schema=(Path(__file__).resolve().parents[2]/"crates/core/src/schema.sql").read_text(encoding="utf-8")
    for pair in [(8,10),(9,10),(10,8),(10,9)]:
        check(*pair,binaries,schema)

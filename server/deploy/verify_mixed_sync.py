"""Exercise two isolated desktop clients against real v8 through v12 service executables."""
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


def isolated_env(home):
    return dict(os.environ, HOME=str(home), USERPROFILE=str(home), APPDATA=str(home),
               XDG_CONFIG_HOME=str(home), XDG_DATA_HOME=str(home), HARNESS_SCOPE_TOKEN=TOKEN)


def launch(stack, binary, db, local, home):
    bind = endpoint()
    args = [str(binary), "--bind", bind, "--db", str(db)]
    proc = subprocess.Popen(args + (["--local"] if local else []), env=isolated_env(home), stdout=subprocess.DEVNULL)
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
        # Windows known folders can ignore HOME and APPDATA overrides. Suppress
        # all one-time discovery before either binary can start its collector.
        db.executemany("INSERT INTO meta VALUES(?,'true')",
                       [(name+"_source_initialized",) for name in
                        ("cherry","lmstudio","gpt_img_studio","gemini","antigravity","antigravity_cli")])
        cost = dict(amountUsd="1.25",method="reported",priceSource="test",pricingModel=None,pricedAt=0,ruleVersion="fixture",snapshot=None)
        for i in range(202):
            rec = dict(deviceId=device,id=f"fixture-{i}",harness="codex",parserVersion="fixture",
                       occurredAt=1770000000+i,model="fixture",grain="event",count=1,
                       sessionId=f"session-{i%3}",requestMetadata=dict(reasoningEffort="high"),
                       tokens=dict(input=100,output=60,cacheRead=0,cacheWrite=0),cost=cost,
                       recordSource="session",revision=1,deleted=i==201)
            raw=json.dumps(rec,separators=(",",":"))
            db.execute("INSERT INTO records VALUES(?,?,1,?,'fixture')",(device,rec["id"],raw))
            db.execute("INSERT INTO outbox VALUES(?,1,?)",(rec["id"],raw))
        db.commit()


def check(server_version, client_versions, binaries, schema, work_dir=None):
    with ExitStack() as paths, ExitStack() as stack:
        if work_dir:
            root = Path(tempfile.mkdtemp(prefix="mixed-sync-", dir=work_dir))
        else:
            root = Path(paths.enter_context(tempfile.TemporaryDirectory(prefix="mixed-sync-")))
        server,health=launch(stack,binaries[server_version],root/"server.db",False,root)
        if (health["schemaVersion"],health["protocolVersion"])!=(server_version,4):
            raise ValueError("Wrong server build")
        clients=[]
        for device,client_version in zip(("client-a","client-b"),client_versions,strict=True):
            path=root/(device+".db")
            seed(path,device,server,schema)
            if client_version >= 11:
                subprocess.run([str(binaries[client_version]),"--compact","--local","--db",str(path)],
                               env=isolated_env(root),check=True,timeout=30)
                with closing(sqlite3.connect(path)) as db:
                    if db.execute("SELECT count(*) FROM local_facts WHERE payload IS NULL").fetchone() != (202,):
                        raise ValueError("Expected cold pending facts before first upload")
            base,_=launch(stack,binaries[client_version],path,True,root)
            clients.append((base,path,client_version))
        for _ in range(2):
            for base,_,_ in clients:
                api(base+"/api/command", {"name":"sync","args":{}})
        for _,path,client_version in clients:
            with closing(sqlite3.connect(path.resolve().as_uri()+"?mode=ro",uri=True)) as db:
                queue, mirror = ("pending_usage", "mirror_facts") if client_version >= 10 else ("outbox", "remote_records")
                if (db.execute("SELECT count(*) FROM file_state").fetchone()[0] != 0
                    or db.execute("pragma user_version").fetchone()[0] != client_version
                    or db.execute(f"select count(*) from {queue}").fetchone()[0] != 0
                    or db.execute(f"select count(*) from {mirror}").fetchone()[0] != 202):
                    raise ValueError("Mixed-version client did not converge")
                projected = db.execute("""SELECT count(*),sum(deleted),count(distinct session_id)
                    FROM usage_index WHERE json_extract(request_metadata,'$.reasoningEffort')='high'
                    AND session_id='session-' || (cast(substr(id,9) AS INTEGER)%3)""").fetchone()
                if projected != (404,2,3):
                    raise ValueError("Local/remote metadata or session IDs differed")
        if server_version >= 12:
            # Stop both clients and the server, archive the uploaded records,
            # then read every page after restart, including the last tombstone.
            stack.close()
            path = root/"server.db"
            subprocess.run([str(binaries[server_version]),"--compact","--db",str(path)],
                           env=isolated_env(root),check=True,timeout=60)
            with closing(sqlite3.connect(path)) as db:
                if db.execute("SELECT count(*) FROM server_facts WHERE payload IS NULL").fetchone() != (404,):
                    raise ValueError("Expected all server facts to archive")
            server,_ = launch(stack,binaries[server_version],path,False,root)
            cursor = 0
            found = {}
            while True:
                page = api(f"{server}/v1/changes?after={cursor}&limit=79&protocolVersion=4")
                for change in page["changes"]:
                    record = change["record"]
                    if change["seq"] <= cursor or record["requestMetadata"]["reasoningEffort"] != "high":
                        raise ValueError("Invalid archived revision")
                    cursor = change["seq"]
                    found[record["deviceId"],record["id"]] = record["deleted"]
                if page["nextCursor"] != cursor or (page["hasMore"] and not page["changes"]):
                    raise ValueError("Invalid archive cursor")
                if not page["hasMore"]:
                    break
            if found != {(d,f"fixture-{i}"):i==201 for d in ("client-a","client-b") for i in range(202)}:
                raise ValueError("Cold sync differed")
        else:
            with closing(sqlite3.connect(root/"server.db")) as db:
                result=db.execute("select count(*),sum(json_extract(payload,'$.deleted')),count(distinct device_id) from server_records").fetchone()
                if result!=(404,2,2):
                    raise ValueError("Server facts/tombstones differed")
        print(f"server v{server_version}, clients {client_versions}: 404 revisions including 2 tombstones",flush=True)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    for version in (8,9,10,11,12):
        parser.add_argument(f"--v{version}",type=Path,required=version==10)
    parser.add_argument("--work-dir", type=Path, help="Keep isolated databases here for inspection")
    args=parser.parse_args()
    binaries={v:p.resolve() for v in (8,9,10,11,12) if (p:=getattr(args,f"v{v}"))}
    if len(binaries)<2:
        parser.error("Supply at least two different versions")
    schema=(Path(__file__).resolve().parents[2]/"crates/core/src/schema.sql").read_text(encoding="utf-8")
    for old in (8,9):
        if old in binaries:
            check(old,(10,10),binaries,schema,args.work_dir)
            check(10,(old,old),binaries,schema,args.work_dir)
    if 11 in binaries:
        for server in (10,11):
            check(server,(10,11),binaries,schema,args.work_dir)
    if 12 in binaries:
        check(12,(10,11 if 11 in binaries else 10),binaries,schema,args.work_dir)

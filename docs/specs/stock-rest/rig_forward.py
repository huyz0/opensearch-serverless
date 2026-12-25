"""AC-2, AC-3, AC-6, AC-10 rig check: requests the member forwards answer as a Java node's.

Run with the stock rig up (scripts/stock-rig/rig.py up --nodes 3), index rig-a
created, and a member serving HTTP on 127.0.0.1:19210. Compares status and body
(for HEAD, the headers, letter case aside, but traceparent and content-length) through the member
and through a Java node, sends a body one byte over 100 MiB to both, sends a
25 MiB bulk request through the member and counts its documents, runs a 60 s
wait for green on a yellow index through the member and a Java node at once,
and checks _cat/nodes through the member lists rust-1. Exits 1 on any difference.
"""
import json, subprocess, threading, time
M="http://127.0.0.1:19210"; J="http://127.0.0.1:19200"
def c(base, method, path, data=None, ctype="application/json", out="/tmp/out"):
    cmd=["curl","-s","-o",out,"-w","%{http_code}","-X",method,base+path]
    if method=="HEAD": cmd=["curl","-s","-I","-o",out,"-w","%{http_code}",base+path]
    if data is not None: cmd+=["-H","content-type: "+ctype,"--data-binary","@"+data]
    code=subprocess.run(cmd,capture_output=True,text=True).stdout
    body=open(out,"rb").read()
    if method=="HEAD": body=b"\n".join(l.lower() for l in body.split(b"\r\n") if not l.lower().startswith((b"traceparent",b"content-length")))
    return code, body
cases=[("GET","/no_such_thing/_whatever"),("HEAD","/rig-a"),("HEAD","/nope"),("PUT","/_cluster/health"),("DELETE","/_cluster/state"),
       ("GET","/"+"/".join(["a"]*20)),("GET","/_plugins/_security/api/roles"),("GET","/_plugins/_ml/stats"),("GET","/_cat/nodes?h=name,ip,node.role,cluster_manager&s=name"),
       ("GET","/_cluster/health?wait_for_status=green&timeout=3s")]
res={}
for m,p in cases:
    a=c(M,m,p); b=c(J,m,p)
    res[f"{m} {p}"]= "same" if a==b else f"DIFF {a[0]} {a[1][:150]!r} | {b[0]} {b[1][:150]!r}"
open("/tmp/big1","wb").write(b"x"*(100*1024*1024+1))
a=c(M,"POST","/rig-a/_doc","/tmp/big1"); b=c(J,"POST","/rig-a/_doc","/tmp/big1")
res["413"]=f"member {a[0]} {a[1][:200]!r} | java {b[0]} {b[1][:200]!r}"
import json as _j
with open("/tmp/bulk.ndjson","w") as f:
    for i in range(60000): f.write('{"index":{"_index":"rig-bulk"}}\n'+_j.dumps({"f":"x"*400})+"\n")
a=c(M,"POST","/_bulk?refresh=true","/tmp/bulk.ndjson","application/x-ndjson")
n=_j.loads(c(M,"GET","/rig-bulk/_count")[1])["count"]
res["bulk 25 MiB"]=f"{a[0]} errors={_j.loads(a[1])['errors']} count={n}"
bad = a[0]!="200" or n!=60000
with open("/tmp/yellow.json","w") as f: f.write('{"settings":{"number_of_shards":1,"number_of_replicas":5}}')
c(M,"PUT","/rig-yellow","/tmp/yellow.json")
waits={}
def wait(name, base):
    t=time.time(); got=c(base,"GET","/_cluster/health/rig-yellow?wait_for_status=green&timeout=60s",out="/tmp/out-"+name)
    waits[name]=(got, time.time()-t)
ts=[threading.Thread(target=wait,args=(n,b)) for n,b in (("member",M),("java",J))]
for t in ts: t.start()
for t in ts: t.join()
(am,tm),(aj,tj)=waits["member"],waits["java"]
res["AC-6 green wait 60s"]=f"member {am[0]} after {tm:.0f}s | java {aj[0]} after {tj:.0f}s, bodies {'same' if am[1]==aj[1] else 'DIFF'}"
ac6 = am==aj and am[0]=="408" and abs(tm-tj)<5 and tm>=59
names=c(M,"GET","/_cat/nodes?h=name")[1].decode().split()
res["AC-10 rust-1 listed"]=str("rust-1" in names)
print(json.dumps(res,indent=1))
bad = bad or any(str(v).startswith("DIFF") for v in res.values()) or not res["413"].startswith("member 413") or not ac6 or "rust-1" not in names
raise SystemExit(1 if bad else 0)

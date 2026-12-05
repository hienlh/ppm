# usage: python3 norm.py <dir of driver outputs named <case>-<scenario>-<n>.json>: groups the runs by transcript, ids
# and times left out, each record shown as type, parent (by index) and its content blocks.
import json, sys, glob, collections
def blk(b):
    t=b.get("type")
    if t=="text": return "text:"+b["text"][:60]
    if t=="tool_use": return "tool_use:"+b.get("name","")
    if t=="tool_result":
        c=b.get("content"); c=c if isinstance(c,str) else " ".join(x.get("text","") for x in (c or []))
        return "tool_result%s:%s"%("!" if b.get("is_error") else "", c[:60])
    return t
def norm(lines):
    uid={}
    out=[]
    for i,r in enumerate(lines):
        if r.get("uuid"): uid[r["uuid"]]=i
    for i,r in enumerate(lines):
        m=r.get("message") or {}
        c=m.get("content")
        cs = c[:60] if isinstance(c,str) else [blk(b) for b in (c or [])]
        p=r.get("parentUuid"); pi = uid.get(p,"?" if p else None)
        extra={k:r[k] for k in ("subtype","isMeta","isCompactSummary","toolUseResult") if k in r and k!="toolUseResult"}
        if "toolUseResult" in r: extra["tur"]=str(r["toolUseResult"])[:60]
        out.append(f'{i:2} {r.get("type")}{"/"+m.get("role","") if m else ""} parent={pi} {extra or ""} {cs}')
    return out
res={}
for f in sorted(glob.glob(sys.argv[1].rstrip("/")+"/*-*-[0-9].json")):
    d=json.load(open(f))
    lines=d["transcripts"][0]["lines"]
    res[f]=norm(lines)
groups=collections.defaultdict(dict)
for f,n in res.items():
    k,s,r=f.rsplit("/",1)[1][:-5].split("-")
    groups[s][(k,r)]="\n".join(n)
for s,g in groups.items():
    uniq=collections.OrderedDict()
    for key,txt in sorted(g.items()):
        uniq.setdefault(txt,[]).append("%s#%s"%key)
    print("=== scenario",s,": distinct transcripts",len(uniq))
    for i,(txt,who) in enumerate(uniq.items()):
        print("--- variant",i,":",", ".join(who)); print(txt)

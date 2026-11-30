import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

for(const [port,home,file,sql] of [
    [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
    [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"]
]){
    assert.ok(home.startsWith("/scratch/"));
    const db=new Database(home+"/"+file,{readonly:true});
    const {token}=db.query(sql).get();
    db.close();
    const dir=home+"/card-files";
    mkdirSync(dir,{recursive:true});
    const id="ab".repeat(16);
    const url="http://127.0.0.1:"+port+"/api/card-files/"+id;
    const auth={Authorization:"Bearer "+token};
    const meta={id,name:"clip.mp4",mime:"video/mp4",kind:"video",size:6,sha256:"00".repeat(32),createdAt:"2026-10-01",projectPath:"/scratch/private"};
    writeFileSync(dir+"/"+id+".json",JSON.stringify(meta));
    writeFileSync(dir+"/"+id+".bin","abcdef");
    writeFileSync(dir+"/"+id+".smooth.mp4","smooth");
    assert.equal((await fetch(url)).status,401);
    assert.equal((await fetch(url+"/info?token="+token)).status,401);
    const slice=await fetch(url+"?token="+token,{headers:{Range:"bytes=1-3"}});
    assert.equal(slice.status,206);
    assert.equal(slice.headers.get("content-range"),"bytes 1-3/6");
    assert.equal(await slice.text(),"bcd");
    assert.equal(slice.headers.get("content-security-policy"),"default-src 'none'; sandbox");
    for(const [range,status,body] of [["bytes=-100",206,"abcdef"],["bytes=3-99",206,"def"],["bytes=6-",416,""],["bytes=0-1,4-5",200,"abcdef"]]){
        const response=await fetch(url,{headers:{...auth,Range:range}});
        assert.equal(response.status,status,range);
        assert.equal(await response.text(),body);
    }
    const smooth=await fetch(url+"?variant=smooth&download=1",{headers:auth});
    assert.ok(smooth.headers.get("content-disposition").startsWith('inline; filename="clip (smooth).mp4"'));
    assert.equal(await smooth.text(),"smooth");
    writeFileSync(dir+"/"+id+".json",JSON.stringify({...meta,mime:"text/html",kind:"other"}));
    const download=await fetch(url,{headers:auth});
    assert.equal(download.headers.get("content-type"),"application/octet-stream");
    assert.equal(download.headers.get("x-content-type-options"),"nosniff");
    assert.ok(download.headers.get("content-disposition").startsWith("attachment;"));
    assert.equal((await fetch(url+"?variant=smooth",{headers:auth})).status,404);
    console.log("PASS card file auth, ranges, media variants and safe downloads",port);
}

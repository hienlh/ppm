import assert from "node:assert/strict";
import { Database } from "bun:sqlite";

for (const [port, home, file, query] of [
    [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
    [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
    assert.ok(home.startsWith("/scratch/"));
    const db = new Database(home+"/"+file,{readonly:true});
    const {token} = db.query(query).get();
    const request = async (path, method, data) => {
        const response = await fetch(`http://127.0.0.1:${port}/api/${path}`,{
            method, headers:{ Authorization:"Bearer "+token, "Content-Type":"application/json" },
            body:data === undefined ? undefined : JSON.stringify(data)
        });
        return [response.status,await response.json()];
    };
    const settings = body => request("memory/settings","PUT",body);
    assert.deepEqual(await settings({embedding:{source:"unknown"}}),[400,{ok:false,error:'source must be "off", "local" or "api"'}]);
    assert.deepEqual(await settings({enabled:"false"}),[400,{ok:false,error:"enabled must be a boolean"}]);
    const marker = "fixture-key-"+port;
    const expected = [200,{ok:true,data:{enabled:false,embedding:{source:"off",has_api_key:true,api_model:"fixture-model"}}}];
    assert.deepEqual(await settings({enabled:false,embedding:{source:"off",api_key:marker,api_model:" fixture-model "}}),expected);
    assert.deepEqual(await settings({embedding:{api_key:" "}}),expected);
    if(port===8303){
        for(const [method,patch] of [["GET",undefined],["PUT",{memory:{embedding:{api_key:"replacement"}}}],["PUT",{memory:null}]]){
            const [status,body]=await request("settings/ai",method,patch);
            assert.equal(status,200);
            assert.equal(Object.hasOwn(body.data.memory.embedding,"api_key"),false);
            assert.equal(Object.hasOwn(body.data.memory.embedding,"has_api_key"),false);
        }
        assert.equal(db.query("SELECT json_extract(value,'$.memory.embedding.api_key') = ? AS preserved FROM settings WHERE key='ai'").get(marker).preserved,1);
    }
    assert.deepEqual(await settings({}),expected);
    db.close();
    console.log("PASS memory settings validation, secret preservation and public shape",port);
}

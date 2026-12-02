import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { call } from "/contracts/basic-lib.mjs";

const root="/scratch/media-test";
mkdirSync(root);
// A PCM WAV with one silent sample. Each server opens a real media file.
const wave=Buffer.from("524946462600000057415645666d74201000000001000100401f0000803e00000200100064617461020000000000","hex");
writeFileSync(root+"/tone.wav",wave);
for(const side of ["ts","rs"]){
  assert.equal((await call(side,"/api/projects","POST",{name:"media-test",path:root})).status,201);
  for(const path of [
    "/api/project/media-test/files/transcode?path=tone.wav",
    "/api/fs/transcode?path="+encodeURIComponent(root+"/tone.wav"),
  ]){
    const response=await call(side,path);
    assert.equal(response.status,501,side+" "+path);
    assert.deepEqual(response.body,{ok:false,error:"ffmpeg is not installed or has no working H.264 encoder"});
  }
  for(const path of [
    "/api/project/media-test/files/probe?path=tone.wav",
    "/api/fs/probe?path="+encodeURIComponent(root+"/tone.wav"),
  ]){
    const probe=await call(side,path);
    assert.equal(probe.status,200,side+" "+path);
    assert.equal(probe.body?.ok,true);
    assert.equal(probe.body?.data?.transcodable,false);
    assert.equal(probe.body?.data?.encoder,null);
  }
}
console.log("PASS both servers refuse project and fs transcoding (501) and report transcodable=false without an encoder");

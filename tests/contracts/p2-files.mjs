// Each scratch server gets its own writable tree. All fixture paths and tokens stay in the namespace.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtempSync, writeFileSync, renameSync, truncateSync, appendFileSync, utimesSync, symlinkSync, lstatSync, linkSync, readFileSync, mkdirSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

let referenceIndex, referenceTree, referencePreview, referenceSheet, referenceMedia, referenceDocx;
const searchOracle=new Map();
const contentOracle=new Map();
for (const [port,home,dbFile,sql] of [
  [8305,process.env.PPM_HOME,"ppm.db","SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303,process.env.PPM_RS_HOME,"ppm-rs.db","SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db=new Database(join(home,dbFile),{readonly:true});
  const {token}=db.query(sql).get();
  db.close();
  const base='http://127.0.0.1:'+port;
  const root=mkdtempSync(join(tmpdir(),"ppm-files-"));
  const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
  const api=async(path,method='GET',body)=> {
    const r=await fetch(base+path,{headers,method,body:body===undefined?undefined:JSON.stringify(body)});
    return [r.status,await r.json()];
  };
  assert.equal((await api('/api/projects','POST',{path:root,name:'demo'}))[0],201);
  const f='/api/project/demo/files/';
  const expect=async(path,method,body,status,data)=>assert.deepEqual(await api(f+path,method,body),[status,{ok:true,data}]);
  await expect('create','POST',{path:'nested',type:'directory'},201,{created:'nested',type:'directory'});
  await expect('write','PUT',{path:'nested/đọc.txt',content:'Xin chào\n'},200,{written:'nested/đọc.txt'});
  await expect('read?path=nested/đọc.txt','GET',undefined,200,{content:'Xin chào\n',encoding:'utf-8'});
  const renamed='nested/renamed.txt';
  await expect('rename','POST',{oldPath:'nested/đọc.txt',newPath:renamed},200,{renamed:{from:'nested/đọc.txt',to:renamed}});
  writeFileSync(join(root,'.gitignore'),'*.bin\n');
  writeFileSync(join(root,'nested/blob.bin'),Buffer.from([0,1,2]));
  await expect('list?path=nested','GET',undefined,200,[{name:'blob.bin',type:'file',isIgnored:true},{name:'renamed.txt',type:'file',isIgnored:false}]);
  await expect('read?path=nested/blob.bin','GET',undefined,200,{content:'AAEC',encoding:'base64'});
  await expect('resolve?name=renamed.txt','GET',undefined,200,{matches:[{name:'renamed.txt',path:renamed,type:'file'}]});
  await expect('resolve?name=blob.bin','GET',undefined,200,{matches:[]});
  assert.deepEqual(await api(f+'resolve?name=a%2Fb'),[400,{ok:false,error:'Invalid filename'}]);
  console.log('PASS port',port,'filename lookup, ignored match and invalid basename');
  await expect('compare?file1=nested%2Fblob.bin&file2='+encodeURIComponent(join(root,renamed)),'GET',undefined,200,{original:'AAEC',modified:'Xin chào\n'});
  console.log('PASS port',port,'file diff reads relative binary and absolute text sides');
  const [ticketStatus, archiveTicket] = await api(f + "download/token", "POST");
  assert.equal(ticketStatus, 200);
  const archive = await fetch(base + f + "download/zip?path=nested&dl_token=" + encodeURIComponent(archiveTicket.data.token));
  assert.equal(archive.status, 200);
  assert.equal(archive.headers.get("content-type"), "application/zip");
  const archivePath = join(tmpdir(), "contract-" + port + ".zip");
  writeFileSync(archivePath, Buffer.from(await archive.arrayBuffer()));
  const extracted = Bun.spawnSync(["unzip", "-p", archivePath, "renamed.txt"]);
  assert.equal(extracted.exitCode, 0);
  assert.equal(extracted.stdout.toString(), "Xin chào\n");
  console.log("PASS port", port, "project download ticket opens a ZIP with the expected file contents");
  const form=new FormData();
  form.append('files',new Blob(['upload contents']), 'résumé.txt');
  form.append('targetDir','drop');
  const upload=await fetch(base+f+'upload',{method:'POST',headers:{Authorization:'Bearer '+token},body:form});
  assert.equal(upload.status,201);
  assert.deepEqual((await upload.json()).data.uploaded,[{name:'résumé.txt',path:'drop/résumé.txt',size:15}]);
  await expect('read?path=drop/résumé.txt','GET',undefined,200,{content:'upload contents',encoding:'utf-8'});
  console.log('PASS port',port,'multipart Unicode filename and targetDir after file');
  await expect('copy','POST',{source:'drop',destination:'transfers/copy'},200,{copied:{from:'drop',to:'transfers/copy'}});
  await expect('move','POST',{source:'transfers/copy',destination:'transfers/moved'},200,{moved:{from:'transfers/copy',to:'transfers/moved'}});
  await expect('read?path=transfers/moved/résumé.txt','GET',undefined,200,{content:'upload contents',encoding:'utf-8'});
  assert.deepEqual(await api(f+'copy','POST',{source:'drop',destination:'drop'}),[400,{ok:false,error:'Already exists: drop'}]);
  await expect('delete','DELETE',{path:'transfers'},200,{deleted:'transfers'});
  assert.deepEqual(await api(f+'delete','DELETE',{path:'transfers'}),[404,{ok:false,error:'Not found: transfers'}]);
  console.log('PASS port',port,'recursive copy, move to a new parent, collision and recursive delete');
  const partial=await fetch(base+f+'raw?path='+renamed,{headers:{...headers,Range:'bytes=0-2'}});
  assert.equal(partial.status,206);
  assert.equal(await partial.text(),'Xin');
  const [missing,err]=await api(f+'read?path=missing');
  assert.deepEqual([missing,err],[404,{ok:false,error:'File not found: missing'}]);
  assert.equal((await api(f+'read?path=.git/config'))[0],403);
  console.log('PASS port',port,'nested create, Unicode edit, rename, ignored listing, binary read, byte range, missing and denied paths');
  const indexResponse=await fetch(base+f+'index',{headers:{...headers,'Accept-Encoding':'identity'}});
  assert.equal(indexResponse.status,200);
  const indexBytes=await indexResponse.text();
  const entries=JSON.parse(indexBytes).data;
  assert(entries.some(e=>e.path==='nested/blob.bin' && e.isIgnored));
  assert(entries.some(e=>e.path==='drop/résumé.txt'));
  if(port===8305)referenceIndex=indexBytes;
  else assert.equal(indexBytes,referenceIndex);
  await expect('index?max=1','GET',undefined,200,{tooLarge:true,count:entries.length});
  console.log('PASS port',port,'file index, Unicode, ignored flag and remote threshold');
  for(const params of ["q=résumé","q=ntxt","q=nested%20ren","kind=all&q=./nested","limit=1","q=absent"]) {
    const [status,body]=await api(f+"index/search?"+params);
    assert.equal(status,200);
    if(port===8305)searchOracle.set(params,body);
    else assert.deepEqual(body,searchOracle.get(params));
  }
  console.log("PASS port",port,"ranked file search: Unicode, fuzzy, words, directories, limit and no match");
  const fixed=new Date('2020-05-07T01:02:03.425Z');
  for(const {path} of entries)utimesSync(join(root,path),fixed,fixed);
  const treeResponse=await fetch(base+f+"tree?depth=2",{headers});
  assert.equal(treeResponse.status,200);
  const treeBytes=await treeResponse.text();
  const tree=JSON.parse(treeBytes);
  assert.equal(tree.data.find(e=>e.name==="nested").children.find(e=>e.name==="blob.bin").ignored,true);
  if(port===8305)referenceTree=treeBytes;else assert.equal(treeBytes,referenceTree);
  console.log("PASS port",port,"recursive file tree ordering, sizes, UTC timestamps and ignored fields");
  writeFileSync(join(root,'replace.txt'),'\ufeff🌱ab\r\nsecond');
  for (const query of ["q=ab&include=replace.txt", "q=ab&include=replace.txt&replace=OK", "q=(a)(b)&regex=true&include=replace.txt&replace=$2$1","q=NEVERmatches","q=ab&wholeWord=true&include=replace.txt"]) {
    const result=await api(f+"search?"+query);
    assert.equal(result[0],200);
    if(port===8305)contentOracle.set(query,result);else assert.deepEqual(result,contentOracle.get(query));
  }
  console.log("PASS port",port,"content search Unicode columns, literal and regex replacements, include glob and whole words");
  const edits={files:[{file:'replace.txt',matches:[{line:1,column:2,text:'ab',replacement:'done'}]}]};
  assert.deepEqual(await api(f+"replace","POST",edits),[200,{replaced:1,files:1,skipped:[],failed:[]}]);
  await expect('read?path=replace.txt','GET',undefined,200,{content:'\ufeff🌱done\r\nsecond',encoding:'utf-8'});
  assert.deepEqual(await api(f+"replace","POST",edits),[200,{replaced:0,files:0,skipped:[{file:'replace.txt',reason:'changed'}],failed:[]}]);
  console.log('PASS port',port,'replace verifies UTF-16 columns, preserves BOM/CRLF and skips stale matches');
  const settings='/api/settings/files';
  const projectSettings='/api/projects/demo/settings';
  const globals={filesExclude:[],searchExclude:[],useIgnoreFiles:true};
  assert.deepEqual(await api(settings),[200,{ok:true,data:globals}]);
  assert.deepEqual(await api(settings,'PATCH',{searchExclude:['**/drop',32]}),[200,{ok:true,data:{...globals,searchExclude:['**/drop']}}]);
  assert.deepEqual(await api(projectSettings,'PATCH',{files:{filesExclude:['**/nested']}}),[200,{ok:true,data:{files:{filesExclude:['**/nested']}}}]);
  const filtered=(await api(f+"index"))[1].data;
  assert(!filtered.some(e=>['drop','nested'].includes(e.name)));
  assert.deepEqual(await api(projectSettings,'PATCH',{files:{useIgnoreFiles:false}}),[200,{ok:true,data:{files:{filesExclude:['**/nested'],useIgnoreFiles:false}}}]);
  console.log("PASS port",port,"global and project filters persist, merge, and affect the index");
  const beforeInvalid=(await api(settings))[1].data;
  const invalid=await api(settings,'PATCH',{filesExclude:['**/partial'],useIgnoreFiles:'no'});
  const afterInvalid=(await api(settings))[1].data;
  assert.deepEqual(invalid,[400,{ok:false,error:'useIgnoreFiles must be a boolean'}]);
  assert.deepEqual(afterInvalid,port===8305?{...beforeInvalid,filesExclude:['**/partial']}:beforeInvalid);
  console.log('PASS port',port,'invalid filter PATCH returns 400 with documented persisted state');
  const clients=await Promise.all([1,2].map(()=>new Promise((resolve,reject)=>{
    const socket=new WebSocket("ws://127.0.0.1:"+port+"/ws/global?token="+encodeURIComponent(token));
    const timeout=setTimeout(()=>reject(new Error("watch handshake timed out")),5000);
    socket.onmessage=({data})=>{
      const event=JSON.parse(data);
      if(event.type==="global_ready"){
        socket.send(JSON.stringify({type:"watch",projectName:"demo"}));
        socket.send(JSON.stringify({type:"ping"}));
      }
      if(event.type==="pong"){clearTimeout(timeout);resolve(socket);}
    };
  })));
  try {
    const received=clients.map(socket=>new Promise((resolve,reject)=>{
      const deadline=setTimeout(()=>reject(new Error("external change timed out on "+port)),6000);
      socket.onmessage=({data})=>{
        const event=JSON.parse(data);
        if(event.type==="file:changed" && event.projectName==="demo" && event.path===renamed){
          clearTimeout(deadline);resolve();
        }
      };
    }));
    const change=setInterval(()=>writeFileSync(join(root,renamed),"external edit"),200);
    try{await Promise.all(received);}finally{clearInterval(change);}
    console.log("PASS port",port,"two global WebSocket clients observe external nested file edits");
  } finally {for(const client of clients)client.close();}
  writeFileSync(join(root,'shared-a.txt'),'before');
  linkSync(join(root,'shared-a.txt'),join(root,'shared-b.txt'));
  const hardRead=await api(f+'read?path=shared-a.txt');
  const hardSave=await api(f+'write','PUT',{path:'shared-a.txt',content:'after'});
  assert.deepEqual(hardRead,[200,{ok:true,data:{content:"before",encoding:"utf-8"}}]);
  assert.deepEqual(hardSave,[200,{ok:true,data:{written:"shared-a.txt"}}]);
  assert.equal(readFileSync(join(root,'shared-b.txt'),'utf8'),'after');
  console.log("PASS port",port,"ordinary hard-linked editor file reads and saves through both names");
  const peer = mkdtempSync(join(tmpdir(), "linked-peer-"));
  const external = mkdtempSync(join(tmpdir(), "linked-external-"));
  assert.equal((await api("/api/projects", "POST", {path:peer,name:"peer"}))[0], 201);
  for (const [label, dir] of [["inside", root], ["peer", peer], ["outside", external]]) {
    const target = join(dir, "source.txt");
    const alias = label + "-link.txt";
    writeFileSync(target, "before");
    symlinkSync(target, join(root, alias));
    await expect("read?path=" + alias, "GET", undefined, 200, {content:"before",encoding:"utf-8"});
    await expect("write", "PUT", {path:alias,content:"edited"}, 200, {written:alias});
    assert.equal(readFileSync(target, "utf8"), "edited");
    assert(lstatSync(join(root, alias)).isSymbolicLink());
  }
  const externalReplace = {files:[{file:"outside-link.txt",matches:[{line:1,column:0,text:"edited",replacement:"replaced"}]}]};
  assert.deepEqual(await api(f+"replace","POST",externalReplace),[200,{replaced:0,files:0,skipped:[],failed:[{file:"outside-link.txt",reason:"outside the project"}]}]);
  assert.equal(readFileSync(join(external,"source.txt"),"utf8"),"edited");
  console.log("PASS port",port,"bulk replace respects the reference project boundary");
  async function ticketDownload(prefix, path) {
    const [status, issued] = await api(prefix+"download/token","POST");
    assert.equal(status,200);
    return fetch(base+prefix+"raw?download=true&path="+encodeURIComponent(path)+"&dl_token="+encodeURIComponent(issued.data.token));
  }
  symlinkSync(external,join(root,"external-folder"));
  const folderTicket=(await api(f+"download/token","POST"))[1].data.token;
  const folderZip=await fetch(base+f+"download/zip?path=external-folder&dl_token="+encodeURIComponent(folderTicket));
  assert.equal(folderZip.status,200);
  const zipPath=join(tmpdir(),"linked-folder-"+port+".zip");
  writeFileSync(zipPath,Buffer.from(await folderZip.arrayBuffer()));
  assert.equal(Bun.spawnSync(["unzip","-p",zipPath,"source.txt"]).stdout.toString(),"edited");
  assert.equal((await fetch(base+f+"download/zip?path=external-folder&dl_token="+encodeURIComponent(folderTicket))).status,200);
  const linkedDownload = await ticketDownload(f, "outside-link.txt");
  assert.equal(linkedDownload.status, 200);
  assert.equal(await linkedDownload.text(), "edited");
  console.log("PASS port", port, "project ticket downloaded the external source symlink");
  console.log("PASS port", port, "editor follows in-project, registered-peer and external symlinks on read and save");
  if(port===8303){
    const secretDir=join(home,"secrets");
    mkdirSync(secretDir,{recursive:true});
    const secret=join(secretDir,"fixture");
    const linkedProject=mkdtempSync("/scratch/linked-project-");
    assert.equal((await api("/api/projects","POST",{path:linkedProject,name:"links"}))[0],201);
    const protectedRoute="/api/project/links/files/";
    const alias=join(linkedProject,"fixture-alias.txt");
    writeFileSync(secret,"synthetic fixture");
    symlinkSync(secret, alias);
    assert.equal((await api(protectedRoute+"read?path=fixture-alias.txt"))[0],403);
    assert.equal((await api(protectedRoute+"write","PUT",{path:"fixture-alias.txt",content:"changed"}))[0],403);
    assert.equal(readFileSync(secret,"utf8"),"synthetic fixture");
    unlinkSync(alias);
    symlinkSync(secret, alias);
    assert.equal((await ticketDownload(protectedRoute, "fixture-alias.txt")).status,403);
    unlinkSync(alias);
    console.log("PASS port", port, "protected symlink refused on read and save");
    for(let version=0;version<2;version++){
      linkSync(secret,alias);
      assert.equal((await api(protectedRoute+"read?path=fixture-alias.txt"))[0],403);
      assert.equal((await api(protectedRoute+"write","PUT",{path:"fixture-alias.txt",content:"changed"}))[0],403);
      assert.equal(readFileSync(secret,"utf8"),"synthetic fixture");
      unlinkSync(alias);
      if(version===0){writeFileSync(secret+".new","synthetic fixture");renameSync(secret+".new",secret);}
    }
    linkSync(join(home,dbFile),alias);
    assert.equal((await api(protectedRoute+"read?path=fixture-alias.txt"))[0],403);
    assert.equal((await api(protectedRoute+"write","PUT",{path:"fixture-alias.txt",content:"changed"}))[0],403);
    unlinkSync(alias);
    console.log("PASS port",port,"scratch database inode denied and synthetic secret denied before and after rotation");
  }
  const located = (await api("/api/fs/locate","POST",{project:"demo",paths:[renamed,"nested","not-here","/net/fixture",""]}))[1].data.results;
  assert.deepEqual(located[0],{input:renamed,ok:true,dir:join(root,"nested"),select:join(root,renamed),kind:"file"});
  assert.deepEqual(located[1],{input:"nested",ok:true,dir:join(root,"nested"),select:null,kind:"folder"});
  assert.equal(located[2].error,"There is nothing at "+join(root,"not-here")+".");
  assert.equal(located[3].error,"/net/fixture is on a network mount; PPM does not open it from here.");
  assert.equal(located[4].ok,false);
  console.log("PASS port",port,"batch file location preserves request order, selects files and refuses network roots");
  const clip = join(root, "sample.avi");
  const encoded = Bun.spawnSync(["ffmpeg","-hide_banner","-loglevel","error","-f","lavfi","-i","color=c=blue:s=128x96:r=10:d=0.4","-c:v","mpeg4","-threads","1",clip]);
  assert.equal(encoded.exitCode,0,encoded.stderr.toString());
  const media=await api(f+"probe?path=sample.avi");
  assert.equal(media[0],200);
  assert.equal(media[1].data.video.codec,"mpeg4");
  if(port===8305)referenceMedia=media;else assert.deepEqual(media,referenceMedia);
  assert.deepEqual(await api("/api/fs/probe?path="+encodeURIComponent(clip)),media);
  const video=await fetch(base+f+"transcode?path=sample.avi&sid=scratch-player&token="+encodeURIComponent(token));
  assert.equal(video.status,200);
  assert.equal(video.headers.get("x-ppm-encoder"),media[1].data.encoder);
  assert.equal(Buffer.from(await video.arrayBuffer()).subarray(4,8).toString(),"ftyp");
  assert.deepEqual(await api(f+"transcode?sid=absent","DELETE"),[200,{ok:true,data:{stopped:false}}]);
  console.log("PASS port",port,"FFprobe reports codec and dimensions, FFmpeg streams a fragmented MP4");
  const docx = join(root,"sample.docx");
  const documentBytes = readFileSync(join(import.meta.dir,"sample.docx"));
  writeFileSync(docx,documentBytes);
  const converted = await api(f+"docx-html?path=sample.docx");
  assert.equal(converted[0],200);
  assert(converted[1].data.html.includes("<strong>Xin chào &amp; hello</strong>"));
  assert(converted[1].data.warnings.length>0);
  if(port===8305)referenceDocx=converted;else assert.deepEqual(converted,referenceDocx);
  assert.deepEqual(await api("/api/fs/docx-html?path="+encodeURIComponent(docx)),converted);
  truncateSync(docx,50*1024*1024);
  appendFileSync(docx,documentBytes);
  const limitReply=port===8305 ? converted : [413,{ok:false,error:"File too large to preview."}];
  assert.deepEqual(await api(f+"docx-html?path=sample.docx"),limitReply);
  assert.deepEqual(await api("/api/fs/docx-html?path="+encodeURIComponent(docx)),limitReply);
  console.log("PASS port",port,"Mammoth HTML, warnings and documented 50 MiB limit on both routes");
  const logFile=join(root,"review-large.log");
  writeFileSync(logFile,"x".repeat(6*1024*1024));
  assert.equal((await api(f+"read?path=review-large.log"))[0],200);
  unlinkSync(logFile);
  if(port===8303){
    const large = join(root,"large.txt");
    writeFileSync(large,"");
    truncateSync(large,50*1024*1024+1);
    assert.equal((await api(f+"read?path=large.txt"))[0],413);
    assert.equal((await api(f+"compare?file1=large.txt&file2=replace.txt"))[0],413);
    const result=await api(f+"replace","POST",{files:[{file:"large.txt",matches:[{line:1,column:0,text:"x",replacement:"y"}]}]});
    assert.equal(result[1].failed[0].reason,"File too large (>50MB)");
    unlinkSync(large);
  }
  const workbook = join(root, "sample.xlsx");
  writeFileSync(workbook,readFileSync(join(import.meta.dir,"libreoffice.xlsx")));
  const sheet = await api(f+"xlsx-sheet?path=sample.xlsx");
  assert.equal(sheet[0],200);
  // ppm-rs adds how the sheet looks (display text, styles, widths, merges); the fields TS answers must match.
  const legacySheet=([status,body])=>{const {sheets,sheet:n,rows,columns,truncatedRows,truncatedColumns}=body.data;return [status,{...body,data:{sheets,sheet:n,rows,columns,truncatedRows,truncatedColumns}}];};
  if(port===8305)referenceSheet=sheet;else {
    assert.deepEqual(legacySheet(sheet),referenceSheet);
    assert.ok(Array.isArray(sheet[1].data.styles)&&Array.isArray(sheet[1].data.colWidths)&&typeof sheet[1].data.defaultRowHeight==="number");
  }
  assert.deepEqual(await api("/api/fs/xlsx-sheet?path="+encodeURIComponent(workbook)),sheet);
  assert.deepEqual(await api(f+"xlsx-sheet?path=sample.xlsx&sheet=8"),[404,{ok:false,error:"Sheet not found."}]);
  console.log("PASS port",port,"project and disk preview LibreOffice cells, Unicode, number and date formats");
  mkdirSync(join(root, "preview"));
  writeFileSync(join(root, "preview/page.html"), "<!DOCTYPE html><html><head><title>Demo</title></head><body>Demo</body></html>");
  writeFileSync(join(root, "preview/theme.css"), "body{color:red}");
  symlinkSync(join(external,"source.txt"),join(root,"preview/outside.css"));
  const [issuedStatus, preview] = await api("/api/html-preview","POST",{filePath:"preview/page.html",projectName:"demo"});
  assert.equal(issuedStatus,200);
  const url = new URL(preview.data.url,base);
  const page = await fetch(url);
  assert.equal(page.status,200);
  const policy = page.headers.get("content-security-policy").replaceAll(url.host,"HOST").replaceAll(url.pathname.split("/").at(-2),"TOKEN");
  const markup = await page.text();
  assert(markup.includes('<head><script data-ppm-bridge="1"'));
  if(port===8305)referencePreview={policy,markup};else assert.deepEqual({policy,markup},referencePreview);
  assert.equal(await (await fetch(new URL("theme.css",url))).text(),"body{color:red}");
  assert.equal((await fetch(new URL("outside.css",url))).status,403);
  console.log("PASS port",port,"preview HTML bridge and CSP match, sibling CSS loads and external symlink is refused");
  renameSync(root,root+'-moved');
  assert.deepEqual(await api(f+'read?path=missing'),[404,{ok:false,error:'File not found: missing'}]);
  assert.deepEqual(await api('/api/project/demo/git/repos'),[200,{ok:true,data:{root,rootIsRepo:false,repos:[]}}]);
  console.log('PASS port',port,'registered directory absent: files/read 404, git/repos 200 with empty repos');
  const osPath=join(root+"-moved","desktop résumé.txt");
  assert.deepEqual(await api("/api/fs/write","PUT",{path:osPath,content:"sample"}),[200,{ok:true,data:true}]);
  assert.deepEqual(await api("/api/fs/read?path="+encodeURIComponent(osPath)),[200,{ok:true,data:{content:"sample",path:osPath}}]);
  const uploadPath = join(root + "-moved", "new-folder/upload.bin");
  const putBytes = (overwrite, bytes) => fetch(base + "/api/fs/upload?path=" + encodeURIComponent(uploadPath) + "&overwrite=" + overwrite, {method:"PUT", headers, body:Uint8Array.from(bytes)});
  const firstUpload = await putBytes(0, [0, 255, 1]);
  assert.equal(firstUpload.status, 201);
  assert.deepEqual(await firstUpload.json(), {ok:true,data:{path:uploadPath,size:3}});
  assert.equal((await putBytes(0, [42])).status, 409);
  assert.deepEqual([...readFileSync(uploadPath)], [0, 255, 1]);
  assert.equal((await putBytes(1, [42])).status, 201);
  assert.deepEqual([...readFileSync(uploadPath)], [42]);
  console.log("PASS port", port, "raw binary upload creates parents, preserves colliding file, and overwrites on request");
  const folder=join(root+"-moved","os-ops");
  assert.deepEqual(await api("/api/fs/mkdir","POST",{path:folder,gitInit:false}),[201,{ok:true,data:{path:folder,gitInitialized:false}}]);
  const a=join(folder,"a"); const b=join(folder,"b"); const c=join(folder,"c");
  assert.deepEqual(await api("/api/fs/touch","POST",{path:a}),[201,{ok:true,data:{path:a}}]);
  assert.deepEqual(await api("/api/fs/rename","POST",{path:a,newName:"b"}),[200,{ok:true,data:{from:a,to:b}}]);
  assert.deepEqual(await api("/api/fs/copy","POST",{source:b,destination:c}),[200,{ok:true,data:{source:b,destination:c}}]);
  assert.deepEqual(await api("/api/fs/move","POST",{source:c,destination:a}),[200,{ok:true,data:{source:c,destination:a,crossDevice:false,sourceRemoved:true}}]);
  assert.deepEqual(await api("/api/fs/rmdir","DELETE",{path:folder,permanent:true}),[200,{ok:true,data:{removed:folder,trashed:false,permanent:true}}]);
  console.log("PASS port",port,"OS explorer creates, renames, copies, moves and removes a disposable folder");
  const baseDir=root+'-moved';
  const osBrowse=(await api("/api/fs/browse?path="+encodeURIComponent(baseDir)))[1].data;
  assert.equal(osBrowse.current,baseDir);assert.equal(osBrowse.parent,tmpdir());
  assert.equal(osBrowse.sep,"/");assert.equal(osBrowse.breadcrumbs.at(-1).path,baseDir);
  assert(!osBrowse.entries.some(e=>e.name===".gitignore"));
  const visible=osBrowse.entries.find(e=>e.path===osPath);
  assert.equal(visible.size,6);assert.equal(visible.kind,"file");
  const metadata=(await api("/api/fs/stat?path="+encodeURIComponent(osPath)))[1].data;
  assert.equal(metadata.mtime,visible.modified);assert.equal(metadata.readonly,false);
  const listing=(await api("/api/fs/list?withDirs=1&dir="+encodeURIComponent(baseDir)))[1].data;
  assert.equal(listing.truncated,false);assert(listing.dirs.includes(join(baseDir,"nested")));assert(listing.files.includes(osPath));
  console.log("PASS port",port,"OS browse breadcrumbs, hidden names, file metadata and recursive palette listing");
  const [issued,ticket]=await api("/api/fs/download/token","POST",{path:osPath});
  assert.equal(issued,200);
  const downloadUrl=base+"/api/fs/raw?download=true&path="+encodeURIComponent(osPath)+"&dl_token="+encodeURIComponent(ticket.data.token);
  const transfer=await fetch(downloadUrl,{headers:{Range:"bytes=1-3"}});
  assert.equal(transfer.status,206);assert.equal(await transfer.text(),"amp");
  assert.equal(transfer.headers.get("content-disposition"),"attachment; filename*=UTF-8''desktop%20r%C3%A9sum%C3%A9.txt");
  assert.equal(transfer.headers.get("cache-control"),"no-store");
  assert.equal((await fetch(downloadUrl)).status,401);
  console.log("PASS port",port,"OS editor read/write and single-use Unicode download with byte ranges");
  const absent=mkdtempSync(join(tmpdir(),"unmounted-"));
  assert.equal((await api('/api/projects','POST',{path:absent,name:"unmounted"}))[0],201);
  renameSync(absent,absent+'-hidden');
  for(const route of ["list","index"]){
    const reply=await api('/api/project/unmounted/files/'+route);
    assert.deepEqual(reply,route==="index"?[200,{ok:true,data:[]}]:[404,{ok:false,error:"Directory not found: /"}]);
  }
  const velox=mkdtempSync(join(tmpdir(),"velox-layout-"));
  assert.equal((await api("/api/projects","POST",{path:velox,name:"Velox"}))[0],201);
  renameSync(velox,velox+"-hidden");
  assert.equal((await api("/api/project/Velox/files/read?path=package.json"))[0],404);
  console.log("PASS port",port,"restored Velox package.json tab returns 404 with project unmounted");
  const abort=new AbortController();
  const stream=await fetch(base+'/api/system/resources/stream?token='+token,{signal:abort.signal});
  assert.equal(stream.status,200);
  const reader=stream.body.getReader();const decoder=new TextDecoder();let text='';
  const deadline=setTimeout(()=>abort.abort(),12000);
  try{
    while(!text.includes('event: snapshot')||!text.match(/event: session\s+data: /)){const part=await reader.read();if(part.done)break;text+=decoder.decode(part.value);}
    const session=JSON.parse(text.match(/event: session\s+data: ([^\n]+)/)[1]);
    assert.equal(session.tier,'light');
    assert.equal(session.intervalMs,5000);
    const event=JSON.parse(text.match(/event: snapshot\s+data: ([^\n]+)/)[1]);
    assert(event.system.mem.totalMB>0 && event.system.cpu.cores.length>0);
    assert.equal((await api('/api/system/resources/stream/'+session.sid+'/ping','POST'))[0],200);
    assert.deepEqual(await api('/api/system/resources/stream/'+session.sid,'DELETE'),[200,{ok:true,data:{stopped:true}}]);
    console.log('PASS port',port,'SSE session, host metrics, authenticated lease renewal and teardown');
  }finally{clearTimeout(deadline);abort.abort();}
}

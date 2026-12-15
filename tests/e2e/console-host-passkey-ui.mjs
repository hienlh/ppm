// Run the built scratch harness on Windows. Browser input targets test DOM only, never the OS.
// PPM_PLAYWRIGHT_MODULE, PPM_GATE_UI_DIR, PPM_TEST_ROOT must point to scratch paths.
import { createServer } from 'node:http';
import { readFileSync, mkdirSync, mkdtempSync } from 'node:fs';
import { join, extname, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import assert from 'node:assert/strict';
if(process.platform!=='win32') throw new Error('Windows browser required');
const { chromium }=await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);
const root=process.env.PPM_TEST_ROOT, dir=resolve(process.env.PPM_GATE_UI_DIR);
mkdirSync(root,{recursive:true});const profile=mkdtempSync(join(root,'browser-'));
const shots=join(root,'screenshots');mkdirSync(shots,{recursive:true});
const server=createServer((req,res)=>{try{const path=decodeURIComponent(new URL(req.url,'http://localhost').pathname);const file=resolve(dir,'.'+(path==='/'?'/index.html':path));if(!file.startsWith(dir+'/')&&!file.startsWith(dir+'\\'))throw new Error('outside root');const mime={'.html':'text/html','.js':'text/javascript','.css':'text/css','.woff2':'font/woff2'}[extname(file)];res.setHeader('Content-Type',mime??'application/octet-stream');res.end(readFileSync(file));}catch{res.writeHead(404);res.end();}});
await new Promise(r=>server.listen(0,'127.0.0.1',r));
const url=`http://127.0.0.1:${server.address().port}`;
const context=await chromium.launchPersistentContext(profile,{headless:true,channel:'chrome',env:{...process.env,TEMP:root,TMP:root}});
const errors=[];const page=await context.newPage();page.on('pageerror',e=>errors.push(e.message));
try{
  for(const [label,width,height] of [['desktop',1280,900],['phone',390,844]]){
    await page.setViewportSize({width,height});
    for(const reason of ['auth-unknown-credential','auth-origin','auth-counter','auth-wrong-path','auth-signature','auth-backup-flags','auth-challenge','auth-user-verification','auth-invalid-response','auth-invalid-code','auth-rp-id','auth-failed']){
      await page.goto(`${url}/?reason=${reason}`);await page.getByTestId('console-host-use-code').waitFor();
      assert.ok((await page.getByTestId('console-host-gate-status').innerText()).length>25);
      if(reason==='auth-counter')await page.screenshot({path:join(shots,`${label}-error.png`)});
      await page.getByTestId('console-host-use-code').click();await page.getByTestId('console-host-enroll-code').fill('7K3M9QXR2ABP');
      assert.equal(await page.getByTestId('console-host-enroll-submit').isEnabled(),true);
      if(reason==='auth-origin')await page.screenshot({path:join(shots,`${label}-use-code.png`)});
    }
    for(const path of ['direct','relay']){
      await page.goto(`${url}/?new&path=${path}`);await page.getByTestId('console-host-scan-enrolled').waitFor();
      await page.screenshot({path:join(shots,`${label}-${path}-sign-in.png`)});
      await page.goto(`${url}/?invite&path=${path}`);await page.getByTestId('console-host-relay-code-value').waitFor();
      await page.screenshot({path:join(shots,`${label}-${path}-invite.png`)});
      const bounds=await page.getByTestId('console-host-relay-code').boundingBox();assert.ok(bounds&&bounds.x>=0&&bounds.x+bounds.width<=width);
    }
  }
  assert.deepEqual(errors,[]);console.log('PASS 24 error screens/actions and 8 enrolment/invite layouts; 12 scratch-page screenshots');
}finally{await context.close();await new Promise(r=>server.close(r));}

// Real Rust HTTP/web + 390px Chrome. ALL WebSockets terminate in Playwright.
// No upstream socket, capture, native input, clipboard or live Console Host access.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdirSync, openSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

export async function until(fn, label, timeout=30000) {
  const end=Date.now()+timeout;
  while(Date.now()<end){const value=await fn();if(value)return value;await new Promise(r=>setTimeout(r,100));}
  throw Error('Timed out: '+label);
}
/**
 * Options (all optional; the defaults are the 390px touch phone this fixture always was):
 *   viewport, touchDevice the browser context
 *   settings              PPM's saved device settings (replaces the touch defaults)
 *   status                what /api/console-host/status answers; a function is called per request; null: the server answers
 *   env                   more environment for the scratch server (PPM_CONSOLE_HOST_TEST_PIPES, ...)
 *   waitForViewer         false: stop after the page loads, the caller drives the gates
 *   onContext(ctx, state) hook before the page opens, to add routes
 * The returned `sockets` lists every /ws/remote-desktop socket (with `closed`), `pathUsed` the bodies
 * posted to /api/console-host/path-used.
 */
export async function boot(out, packageDir, port=8417, opts={}) {
  assert.equal(process.platform,'win32');
  assert.ok(![3214,8080,8081,8097].includes(port));
  out=resolve(out); mkdirSync(out,{recursive:true});
  const home=join(out,'home'),data=join(out,'rust');
  mkdirSync(home,{recursive:true});mkdirSync(data,{recursive:true});
  const env={SystemRoot:process.env.SystemRoot,WINDIR:process.env.WINDIR,PATH:process.env.PATH,
    TEMP:out,TMP:out,HOME:home,USERPROFILE:home,APPDATA:home,LOCALAPPDATA:home,
    PPM_HOME:join(out,'ts'),PPM_RS_HOME:data,PPM_RS_PORT:String(port),REMOTE_DESKTOP_ENABLED:'1',...(opts.env??{})};
  const server=spawn(join(packageDir,'ppm.exe'),['__serve__',String(port),'127.0.0.1'],{cwd:out,env,windowsHide:true,
    stdio:['ignore',openSync(join(out,'server.stdout.log'),'w'),openSync(join(out,'server.stderr.log'),'w')]});
  console.log('scratch server PID',server.pid);
  const base=`http://127.0.0.1:${port}`;
  let viewer;
  const wire=[],sockets=[],pathUsed=[];
  const {viewport={width:390,height:844},touchDevice=true,waitForViewer=true,onContext}=opts;
  const settings=opts.settings??{remoteDesktopViewerScreen:'touch',remoteDesktopTouchInputMode:'mouse',remoteDesktopClipboardSync:false};
  const status=opts.status??{supported:true,service:'absent',paths:{counts:{},fallbacks:0}};
  const stop=async()=>{
    try { await viewer?.close(); }
    finally {
      if(server.exitCode===null)server.kill();
      writeFileSync(join(out,'wire.json'),JSON.stringify(wire,null,2));
    }
  };
  process.once('exit',()=>{if(server.exitCode===null)server.kill();});
  try {
    await until(()=>fetch(base+'/api/health').then(r=>r.ok,()=>false),'scratch server');
    const db=new DatabaseSync(join(data,'ppm-rs.db'),{readOnly:true});
    const token=db.prepare('SELECT token FROM auth').get().token;db.close();
    const call=async(path)=>{const r=await fetch(base+path,{headers:{Authorization:'Bearer '+token}});assert.ok(r.ok,path);return r.json();};
    const caps=await call('/api/remote-desktop/capabilities');
    writeFileSync(join(out,'capabilities.json'),JSON.stringify(caps,null,2));
    const {chromium}=await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href);
    const chrome=process.env.CHROME||'C:/Program Files/Google/Chrome/Application/chrome.exe';
    viewer=await chromium.launch({executablePath:chrome,headless:true});
    const browserCdp=await viewer.newBrowserCDPSession();
    const browserPid=(await browserCdp.send('SystemInfo.getProcessInfo')).processInfo.find(p=>p.type==='browser').id;
    console.log('headless browser PID',browserPid);
    const ctx=await viewer.newContext({viewport,hasTouch:touchDevice,isMobile:touchDevice,deviceScaleFactor:1});
    // Fail closed for every socket, including future Console Host transports.
    // Never connectToServer(): no message can reach an OS backend.
    await ctx.routeWebSocket('**/*',socket=>{
      if(!new URL(socket.url()).pathname.endsWith('/ws/remote-desktop')){socket.close();return;}
      const entry={closed:false,send:m=>socket.send(JSON.stringify(m))};sockets.push(entry);
      socket.onClose(()=>{entry.closed=true;});
      socket.onMessage(raw=>{
        const m=JSON.parse(String(raw));
        if(m.type==='auth')socket.send(JSON.stringify({type:'config',codec:'avc1.42c01f',preset:'balanced',held:1,encoder:'libx264'}));
        else if(m.type==='ping')socket.send(JSON.stringify({type:'pong'}));
        else wire.push(m);
      });
    });
    // `status: null` leaves the route to the server itself (a stand-in service on its control pipe, `opts.env`).
    if(opts.status!==null)await ctx.route('**/api/console-host/status',r=>r.fulfill({json:{ok:true,data:typeof status==='function'?status():status}}));
    await ctx.route('**/api/console-host/path-used',r=>{try{pathUsed.push(JSON.parse(r.request().postData()??'{}'));}catch{}r.fulfill({json:{ok:true,data:{}}});});
    if(onContext)await onContext(ctx,{base,token,caps});
    await ctx.addInitScript(({t,s})=>{
      localStorage.setItem('ppm-auth-token',t);
      localStorage.setItem('ppm-settings',JSON.stringify(s));
      window.__rdSent=[];const send=WebSocket.prototype.send;
      WebSocket.prototype.send=function(data){try{const m=JSON.parse(data);if(['pointer','key','text'].includes(m.type))window.__rdSent.push(m);}catch{}return send.call(this,data);};
    },{t:token,s:settings});
    const page=await ctx.newPage();
    await page.goto(base+'/?remoteDesktopWindow=1');
    if(!waitForViewer)return {page,ctx,stop,out,base,wire,sockets,pathUsed,token,caps,browserPid,serverPid:server.pid};
    const warning=page.getByTestId('remote-desktop-warning-continue');
    await until(async()=>await warning.isVisible()||await page.getByTestId('remote-desktop-mobile-view').isVisible(),'viewer gate');
    if(await warning.isVisible())await warning.click();
    await page.locator('[data-testid="remote-desktop-mobile-view"][data-conn-state="streaming"]').waitFor({timeout:45000});
    // Deterministic geometry; video decoding/capture are outside this message-level test.
    await page.getByTestId('remote-desktop-canvas').evaluate(canvas=>{
      canvas.width=1920;canvas.height=1080;
      const c=canvas.getContext('2d');c.fillStyle='#102b3b';c.fillRect(0,0,1920,1080);
      c.fillStyle='#e1f6ff';c.font='48px sans-serif';c.fillText('Scratch desktop - recorded input only',80,100);
      c.strokeStyle='#4b7d93';for(let x=0;x<1920;x+=120){c.beginPath();c.moveTo(x,0);c.lineTo(x,1080);c.stroke();}
    });
    const cdp=await ctx.newCDPSession(page);
    const touch=async(type,points)=>cdp.send('Input.dispatchTouchEvent',{type,touchPoints:points.map((p,i)=>({x:p.x,y:p.y,id:i,radiusX:2,radiusY:2}))});
    return {page,ctx,cdp,touch,stop,out,base,wire,sockets,pathUsed,browserPid,serverPid:server.pid};
  } catch(e){await stop();throw e;}
}

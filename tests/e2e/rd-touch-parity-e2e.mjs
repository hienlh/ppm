// 390px touch -> shipped web -> recording-only WebSocket. Never forwards OS input.
// Usage: PLAYWRIGHT_MODULE=... node tests/e2e/rd-touch-parity-e2e.mjs OUT PACKAGE
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { boot, until } from './fixtures/rd-touch-scratch.mjs';
const r=await boot(process.argv[2],process.argv[3]);
const {page,touch,out}=r;
const results=[];
const pause=ms=>new Promise(ok=>setTimeout(ok,ms));
const clear=async()=>{await page.evaluate(()=>window.__rdSent=[]);};
const sent=()=>page.evaluate(()=>window.__rdSent);
const shot=name=>page.screenshot({path:join(out,name+'.png')});
const pass=name=>{results.push(name);console.log('PASS',name);};
try {
  const box=await page.getByTestId('remote-desktop-mobile-stage-container').boundingBox();
  const finger={x:80,y:box.y+box.height/2};
  await clear();await touch('touchStart',[finger]);await pause(560);
  assert.ok(await page.getByTestId('remote-desktop-click-feedback').isVisible(),'long press feedback ring');
  await shot('01-long-press-ring-390');await touch('touchEnd',[]);
  let clicks=(await sent()).filter(m=>m.type==='pointer'&&m.button==='right');
  assert.equal(clicks.length,2);assert.equal(clicks[0].xFrac,.5);assert.equal(clicks[0].yFrac,.5);
  assert.deepEqual(clicks.map(m=>m.down),[true,false]);
  assert.equal((await sent()).filter(m=>m.button==='left').length,0);
  pass('500ms long press: ring + balanced right-click messages');

  await clear();await touch('touchStart',[finger,{x:130,y:finger.y+15}]);await pause(70);await touch('touchEnd',[]);
  clicks=(await sent()).filter(m=>m.button==='right');
  assert.equal(clicks.length,2);assert.equal(clicks[0].xFrac,.5);assert.equal(clicks[0].yFrac,.5);
  assert.deepEqual(clicks.map(m=>m.down),[true,false]);
  pass('two-finger Mouse tap lands at cursor, away from fingers');await shot('02-two-finger-390');

  await page.getByTestId('remote-desktop-right-click-button').tap();await clear();
  await touch('touchStart',[finger]);await pause(60);await touch('touchEnd',[]);
  assert.equal((await sent()).filter(m=>m.button==='right').length,2);
  assert.equal(await page.getByTestId('remote-desktop-right-click-button').getAttribute('aria-pressed'),'false');
  pass('Right click chip arms one tap then resets');

  await clear();
  await touch('touchStart',[finger]);await pause(40);await touch('touchEnd',[]);await pause(70);
  await touch('touchStart',[finger]);await touch('touchMove',[{x:finger.x+40,y:finger.y+20}]);await pause(620);
  await touch('touchMove',[{x:finger.x+70,y:finger.y+30}]);await pause(80);await touch('touchEnd',[]);
  const drag=(await sent()).filter(m=>m.type==='pointer');
  const presses=drag.filter(m=>m.button==='left'&&m.down);
  const releases=drag.filter(m=>m.button==='left'&&m.down===false);
  assert.equal(presses.length,2);assert.equal(releases.length,2);
  assert.equal(presses[1].xFrac,.5);assert.ok(releases[1].xFrac>.5);
  assert.ok(drag.some(m=>m.button===null&&m.xFrac>.5));
  const downIndex=drag.indexOf(presses[1]), upIndex=drag.indexOf(releases[1]);
  assert.ok(upIndex>downIndex+1);
  assert.ok(drag.slice(downIndex+1,upIndex).some(m=>m.button===null));
  pass('tap then tap-and-drag sends left press, movement and release');await shot('03-drag-drop-390');

  await page.getByTestId('remote-desktop-mode-toggle').tap();
  const mid={x:box.x+box.width/2,y:box.y+box.height/2};
  await touch('touchStart',[{x:mid.x-50,y:mid.y},{x:mid.x+50,y:mid.y}]);
  await touch('touchMove',[{x:mid.x-100,y:mid.y},{x:mid.x+100,y:mid.y}]);await touch('touchEnd',[]);
  await pause(100);
  const video=await page.getByTestId('remote-desktop-canvas').evaluate(c=>{
    const b=c.getBoundingClientRect(),scale=Math.min(b.width/c.width,b.height/c.height);
    return {left:b.x+(b.width-c.width*scale)/2,top:b.y+(b.height-c.height*scale)/2,width:c.width*scale,height:c.height*scale};
  });
  assert.ok(video.width>box.width*1.5,'pinch actually zoomed');
  await clear();await touch('touchStart',[{x:mid.x+30,y:mid.y},{x:mid.x+70,y:mid.y}]);await pause(60);await touch('touchEnd',[]);
  clicks=(await sent()).filter(m=>m.button==='right');assert.equal(clicks.length,2);
  assert.ok(Math.abs(clicks[0].xFrac-(mid.x+50-video.left)/video.width)<.005);
  assert.ok(Math.abs(clicks[0].yFrac-(mid.y-video.top)/video.height)<.005);
  pass('Touch mode two-finger tap uses zoom-aware midpoint');await shot('03-touch-midpoint-zoom-390');
  await page.getByRole('button',{name:'Reset zoom',exact:true}).tap();
  await page.getByTestId('remote-desktop-mode-toggle').tap();

  await page.getByRole('button',{name:'Keyboard',exact:true}).tap();
  const bar=page.getByTestId('remote-desktop-mobile-key-bar');await bar.getByRole('button',{name:'Fn',exact:true}).tap();
  for(let n=1;n<=12;n++){
    await clear();await bar.getByRole('button',{name:`F${n}`,exact:true}).tap();
    assert.deepEqual((await sent()).filter(m=>m.type==='key').map(m=>[m.code,m.down]),[[`F${n}`,true],[`F${n}`,false]]);
  }
  pass('Fn F1–F12 all emit balanced down/up messages');await shot('04-fn-keys-390');
  for(const [label,codes] of [['Alt+F4',['AltLeft','F4']],['PrtSc',['PrintScreen']],['Ctrl+Shift+Esc',['ControlLeft','ShiftLeft','Escape']]]){
    await clear();await bar.getByRole('button',{name:label,exact:true}).tap();
    assert.deepEqual((await sent()).map(m=>[m.code,m.down]),[...codes.map(c=>[c,true]),...codes.toReversed().map(c=>[c,false])]);
  }
  pass('Alt+F4, PrtSc, Ctrl+Shift+Esc produce balanced recorded sequences');
  await page.getByTestId('remote-desktop-virtual-keyboard-input').evaluate(el=>el.blur());
  await page.getByRole('button',{name:'More',exact:true}).tap();
  for(const [size,px] of [['small',14],['medium',22],['large',32]]){
    await page.getByTestId('remote-desktop-mobile-cursor-size-'+size).tap();
    assert.equal(Math.round((await page.getByTestId('remote-desktop-virtual-cursor').boundingBox()).width),px);
    await shot('05-cursor-'+size+'-390');
  }
  pass('cursor Small/Medium/Large renders 14/22/32px');
  assert.equal(await page.evaluate(()=>JSON.parse(localStorage.getItem('ppm-settings')).remoteDesktopCursorSize),'large');
  const heights=await page.getByTestId('remote-desktop-right-click-button').evaluate(el=>el.getBoundingClientRect().height);
  assert.equal(heights,26);assert.equal((await page.getByRole('button',{name:'More',exact:true}).boundingBox()).height,22);
  pass('phone toolbar text 26px and icons 22px');
  writeFileSync(join(out,'results.json'),JSON.stringify({passed:results.length,failed:0,results,serverPid:r.serverPid},null,2));
} catch(e){writeFileSync(join(out,'results.json'),JSON.stringify({passed:results.length,failed:1,results,error:e.message},null,2));throw e;}
finally{await r.stop();console.log('Stopped scratch server PID',r.serverPid);}

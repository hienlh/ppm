import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

test('fixture opens one prompt hook per turn, never for an active-turn push', async () => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./fixtures/rules-matrix-session-cli.mjs', import.meta.url)), '--session-id', 'fixture-session'],
    {windowsHide:true,stdio:['pipe','pipe','pipe']});
  const frames = [], waits = [];
  createInterface({input:child.stdout}).on('line', line => {
    frames.push(JSON.parse(line));
    for (const notify of waits.splice(0)) notify();
  });
  const send = value => child.stdin.write(JSON.stringify(value) + '\n');
  const until = async predicate => {
    const deadline = Date.now() + 5000;
    while (!frames.some(predicate)) {
      assert.ok(Date.now() < deadline, 'fixture protocol response');
      await new Promise(resolve => { const timer=setTimeout(resolve,50); waits.push(() => {clearTimeout(timer);resolve();}); });
    }
    return frames.find(predicate);
  };
  const hooks = () => frames.filter(f=>f.type==='control_request' && f.request.subtype==='hook_callback');
  const user = content => ({type:'user',session_id:'fixture-session',message:{content}});
  const ack = id => send({type:'control_response',response:{subtype:'success',request_id:id,response:{}}});
  try {
    send({type:'control_request',request_id:'init',request:{subtype:'initialize',hooks:{UserPromptSubmit:[{hookCallbackIds:['fixture-hook']}]}}});
    await until(f=>f.response?.request_id==='init');
    send(user('First turn'));
    const first = await until(f=>f.request?.subtype==='hook_callback');
    send(user('Pushed while that turn is running'));
    send({type:'control_request',request_id:'after-push',request:{subtype:'set_model'}});
    await until(f=>f.response?.request_id==='after-push');
    assert.equal(hooks().length,1);
    assert.equal(first.request.input.prompt,'First turn');
    ack(first.request_id);
    await until(f=>f.type==='result');
    send(user('Second turn'));
    const second = await until(f=>f.request?.subtype==='hook_callback' && f.request_id!==first.request_id);
    assert.equal(hooks().length,2);
    assert.equal(second.request.input.prompt,'Second turn');
    ack(second.request_id);
  } finally {
    child.kill(); // Only this test's exact owned process.
    await new Promise(resolve=>child.once('close',resolve));
  }
});

// Deterministic model boundary: real PPM MCP access and approval, no model credentials.
import { createInterface } from 'node:readline';
import { readFileSync } from 'node:fs';
const args=process.argv.slice(2);
if(args.includes('--version')){console.log('2.1.0 (scratch fixture)');process.exit(0);}
const emit=v=>process.stdout.write(JSON.stringify(v)+'\n');
let access;
for(let i=0;i<args.length;i++)if(args[i]==='--mcp-config'){
  const raw=args[i+1],cfg=JSON.parse(raw.startsWith('{')?raw:readFileSync(raw,'utf8'));
  access??=cfg.mcpServers?.['ppm-assistant'];
}
if(!access)throw Error('No Assistant MCP access');
for await(const line of createInterface({input:process.stdin})){
  const f=JSON.parse(line);
  if(f.type==='control_request')emit({type:'control_response',response:{subtype:'success',request_id:f.request_id,response:{}}});
  else if(f.type==='user'){
    const c=f.message?.content,text=typeof c==='string'?c:(c??[]).map(p=>p.text??'').join('\n');
    const m=/PPM315_REMOVE ([A-Za-z0-9_-]{43})/.exec(text);if(!m)continue;
    const sid=f.session_id||args[args.indexOf('--session-id')+1];
    emit({type:'system',subtype:'init',session_id:sid,tools:[],mcp_servers:[]});
    try{
      const listed=await fetch(access.url,{method:'POST',headers:{...access.headers,'Content-Type':'application/json'},body:JSON.stringify({jsonrpc:'2.0',id:0,method:'tools/call',params:{name:'remote_desktop_passkeys_list',arguments:{}}})});
      const listReply=await listed.json();
      const metadata=JSON.parse(listReply.result.content[0].text);
      if(!metadata.passkeys?.some(p=>p.id===m[1])||listReply.result.isError)throw Error('Assistant list did not return selected passkey');
      if(metadata.passkeys.some(p=>Object.keys(p).some(k=>!['id','name','door','createdAt','lastUsedAt','synced'].includes(k))))throw Error('Unexpected passkey metadata');
      const r=await fetch(access.url,{method:'POST',headers:{...access.headers,'Content-Type':'application/json'},body:JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'remote_desktop_passkey_remove',arguments:{id:m[1]}}})});
      const result=JSON.stringify(await r.json());
      emit({type:'assistant',session_id:sid,message:{id:'owner-result',role:'assistant',content:[{type:'text',text:result}]}});
      emit({type:'result',subtype:'success',session_id:sid,is_error:false,result,num_turns:1});
    }catch(e){emit({type:'result',subtype:'error_during_execution',session_id:sid,is_error:true,errors:[e.message],num_turns:1});}
  }
}

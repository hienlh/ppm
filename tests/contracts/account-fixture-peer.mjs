import assert from "node:assert/strict";
assert.equal(process.env.HOME,"/scratch/home");
import net from "node:net";
import http from "node:http";
const proxy=http.createServer();
proxy.on("connect",(req,socket,head)=>{
  if(req.url!=="api.anthropic.com:443"){socket.destroy();return}
  const upstream=net.connect(18443,"127.0.0.1",()=>{
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if(head.length)upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error",()=>socket.destroy());
  socket.on("error",()=>upstream.destroy());
});
proxy.listen(18444,"127.0.0.1");
Bun.serve({hostname:"127.0.0.1",port:18443,tls:{key:Bun.file("/scratch/peer.key"),cert:Bun.file("/scratch/peer.pem")},async fetch(request){
  const path=new URL(request.url).pathname;
  if(path==="/health") return new Response("ok");
  if(path==="/v1/oauth/token"){
    const body=await request.json();
    if(body.grant_type==="authorization_code" && body.code!=="fixture-code")
      return Response.json({error_description:"Invalid fixture code."},{status:400});
    if(body.grant_type==="authorization_code" && !/^[\w-]{128}$/.test(body.code_verifier))
      return Response.json({error:"pkce"},{status:400});
    return Response.json({access_token:body.grant_type==="refresh_token"?"sk-ant-oat-fixture-renewed":"sk-ant-oat-fixture",refresh_token:"refresh-fixture",expires_in:3600});
  }
  if(!["Bearer sk-ant-oat-fixture","Bearer sk-ant-oat-fixture-renewed"].includes(request.headers.get("authorization")))
    return Response.json({error:"invalid fixture token"},{status:401});
  if(path==="/api/oauth/profile")return Response.json({account:{uuid:"fixture-profile",email:"oauth@example.invalid",display_name:"Fixture"},organization:{name:"Team",uuid:"fixture-org"}});
  // As Anthropic does: free limit resets are listed, and claimed, only by Claude Code itself
  // (TS src/services/claude-cli-identity.ts); anything else reads `ineligible_reason: "surface"`.
  const asClaudeCode=/^claude-cli\/\d+\.\d+\.\d+ \(external, cli\)$/.test(request.headers.get("user-agent")??"")&&request.headers.get("x-app")==="cli";
  if(path==="/api/oauth/usage")return Response.json({five_hour:{utilization:100,resets_at:"2030-01-01T00:00:00Z"},seven_day:{utilization:6,resets_at:"2030-01-06T00:00:00Z"},cedar_ember:asClaudeCode?{eligible:true,at_limit:true,grants:[{id:"demo",label:"Fixture reset",usable_now:true,resets_left:1,resets_total:1,clears:["five_hour"]}]}:{eligible:false,ineligible_reason:"surface",grants:[]}});
  if(path==="/api/organizations/fixture-org/reset_rate_limits"){
    if(!asClaudeCode)return Response.json({result:"ineligible",reason:"surface"});
    const body=await request.json();
    assert.equal(body.program,"cedar_ember");assert.equal(body.grant_id,"demo");assert.match(body.request_id,/^[0-9a-f-]{36}$/);
    return Response.json({result:"reset",resets_left:0});
  }
  return Response.json({error:"unknown fixture route"},{status:404});
}});

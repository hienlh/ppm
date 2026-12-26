// Reattaches to a scratch terminal by id and reports whether its shell carries PPM_CHAT_TOKEN, printing a marker only
// (R1=YES=R2 / R1=NO=R2), never the value. The scratch token arrives in SCRATCH_TOKEN and is never printed.
const [id] = process.argv.slice(2);
const ws = new WebSocket(`ws://127.0.0.1:8521/ws/project/alpha/terminal/${id}?token=${encodeURIComponent(process.env.SCRATCH_TOKEN)}`);
let out = "";
ws.onmessage = (e) => { out += typeof e.data === "string" ? e.data : ""; };
ws.onopen = async () => {
  await new Promise((r) => setTimeout(r, 1500));
  const replayKnowsChatLine = out.includes("PPM_CHAT_TOKEN");
  ws.send("\x03");
  await new Promise((r) => setTimeout(r, 500));
  ws.send("if defined PPM_CHAT_TOKEN (set R=YES) else (set R=NO)\r");
  await new Promise((r) => setTimeout(r, 500));
  ws.send("echo R1=%R%=R2\r");
  await new Promise((r) => setTimeout(r, 2000));
  const m = out.match(/R1=(YES|NO)=R2/);
  console.log("existing terminal (replay shows the chat's typed line):", replayKnowsChatLine);
  console.log("result:", m ? m[0] : "no marker seen");
  ws.close();
};
ws.onerror = () => { console.log("socket error"); process.exit(1); };

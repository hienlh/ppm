// Scratch UI harness: no native host, desktop capture or OS input.
import { createRoot } from "react-dom/client";
import { ConsoleHostGate } from "../../../../src/web/remote-viewer/console-host/console-host-gate";
import { ConsoleHostRelayCode } from "../../../../src/web/remote-viewer/console-host/console-host-relay-code";
import "../../../../src/web/console-host-page/console-host.css";
const q = new URLSearchParams(location.search);
const path = q.get("path") === "relay" ? "relay" : "direct";
const code = q.has("invite");
document.documentElement.classList.add("dark");
createRoot(document.getElementById("root")!).render(<div style={{height:"100dvh",position:"relative"}}>
  {code ? <ConsoleHostRelayCode state={{status:"ready",path,code:"7K3M9QXR2ABP",expiresAt:Date.now()+600000}} ppmOrigin="https://ppm.example" directOrigin="https://machine.example:8444" onRetry={()=>{}} onScan={()=>{}} onClose={()=>{}} />
    : <ConsoleHostGate state={q.has("new") ? "needs-enroll" : "closed"} detail={q.get("reason") ?? "auth-counter"} path={path} onScan={async()=>{}} onEnroll={async()=>{}} onReconnect={()=>{}} />}
</div>);

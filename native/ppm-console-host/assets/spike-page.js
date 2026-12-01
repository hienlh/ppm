// Console Host spike viewer. Talks only to the service that served this page (same origin).
"use strict";
const $ = (id) => document.getElementById(id);
const canvas = $("screen");
const ctx = canvas.getContext("2d");
let ws = null;
let served = false;

function status(text) { $("status").textContent = text; }
function send(msg) { if (ws && ws.readyState === 1) ws.send(JSON.stringify(msg)); }

function connect() {
  const code = $("code").value.trim();
  if (!code) return;
  ws = new WebSocket(`wss://${location.host}/ws`);
  ws.binaryType = "blob";
  ws.onopen = () => { send({ t: "auth", code }); $("code").value = ""; };
  ws.onmessage = async (ev) => {
    if (typeof ev.data !== "string") {
      const bitmap = await createImageBitmap(ev.data);
      if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
        canvas.width = bitmap.width; canvas.height = bitmap.height;
      }
      ctx.drawImage(bitmap, 0, 0);
      bitmap.close();
      return;
    }
    const msg = JSON.parse(ev.data);
    if (msg.t === "hello") status(`run ends ${new Date(msg.runEndsAt * 1000).toLocaleTimeString()}`);
    if (msg.t === "authed") { $("signin").classList.add("hidden"); $("controls").classList.remove("hidden"); }
    if (msg.t === "surface") {
      served = msg.kind !== "none" && msg.kind !== "unknown";
      $("surface").textContent = `surface: ${msg.kind}${msg.desktop ? ` (${msg.desktop})` : ""}`;
      if (!served) { ctx.fillStyle = "#000"; ctx.fillRect(0, 0, canvas.width, canvas.height); }
    }
    if (msg.t === "capture") status(`${msg.method} ${msg.width}x${msg.height}${msg.error ? ` error: ${msg.error}` : ""}`);
    if (msg.t === "error" || msg.t === "bye") status(msg.message || msg.reason);
  };
  ws.onclose = () => {
    $("surface").textContent = "not connected";
    $("signin").classList.remove("hidden");
    $("controls").classList.add("hidden");
  };
}

function frac(ev) {
  const r = canvas.getBoundingClientRect();
  const clamp = (v) => Math.min(1, Math.max(0, v));
  return { x: clamp((ev.clientX - r.left) / r.width), y: clamp((ev.clientY - r.top) / r.height) };
}

// Moves are coalesced to one per animation frame so they stay well under the service's limit.
let pendingMove = null;
canvas.addEventListener("pointermove", (ev) => {
  if (!served || !ev.isTrusted) return;
  const first = pendingMove === null;
  pendingMove = frac(ev);
  if (first) requestAnimationFrame(() => { send({ t: "pointer", ...pendingMove }); pendingMove = null; });
});
for (const [type, down] of [["pointerdown", true], ["pointerup", false]]) {
  canvas.addEventListener(type, (ev) => {
    if (!served || !ev.isTrusted) return;
    ev.preventDefault();
    if (down) canvas.focus();
    const button = ev.button === 2 ? "right" : "left";
    send({ t: "pointer", ...frac(ev), button, down });
  });
}
canvas.addEventListener("contextmenu", (ev) => ev.preventDefault());
canvas.addEventListener("wheel", (ev) => { if (served) { ev.preventDefault(); send({ t: "wheel", dy: -ev.deltaY }); } }, { passive: false });
for (const [type, down] of [["keydown", true], ["keyup", false]]) {
  canvas.addEventListener(type, (ev) => {
    if (!served || !ev.isTrusted || !ev.code) return;
    ev.preventDefault();
    send({ t: "key", code: ev.code, down });
  });
}

$("connect").onclick = connect;
$("code").addEventListener("keydown", (ev) => { if (ev.key === "Enter") connect(); });
$("sas").onclick = () => send({ t: "sas" });
$("release").onclick = () => send({ t: "releaseAll" });
$("gdi").onclick = () => send({ t: "capture", method: "gdi" });
$("dxgi").onclick = () => send({ t: "capture", method: "dxgi" });
$("sendText").onclick = () => {
  const text = $("text").value;
  if (text) { send({ t: "text", text: text.slice(0, 256) }); $("text").value = ""; }
};
for (const b of document.querySelectorAll("[data-key]")) {
  b.onclick = () => { send({ t: "key", code: b.dataset.key, down: true }); send({ t: "key", code: b.dataset.key, down: false }); };
}

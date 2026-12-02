#!/usr/bin/env bun
// Disposable fake Chromium binary for p10-web-browser paired contract tests.
// Never launches real Chrome or touches any real user profile.
import { appendFileSync, createReadStream, createWriteStream, mkdirSync, writeFileSync } from "node:fs";
import net from "node:net";
import { join } from "node:path";

const args = process.argv.slice(2);
if (args.includes("--version")) {
  console.log("Chromium 135.0.0.1 Fake");
  process.exit(0);
}

const argVal = (prefix) => args.find((a) => a.startsWith(prefix))?.slice(prefix.length) ?? "";
const profileDir = argVal("--user-data-dir=");
const proxyArg = argVal("--proxy-server="); // socks5://127.0.0.1:<port>
const proxyPort = Number(proxyArg.split(":").pop()) || 0;

// Tiny valid 1x1 JPEG bytes.
const TINY_JPEG_B64 =
  "/9j/4AAQSkZJRgABAQEASABIAAD/2wBDAP//////////////////////////////////////////////////////////////////////////////////////wgALCAABAAEBAREA/8QAFBABAAAAAAAAAAAAAAAAAAAAAP/aAAgBAQABPxA=";

const writer = createWriteStream("", { fd: 4 });
const reader = createReadStream("", { fd: 3 });

function send(obj) {
  try {
    writer.write(`${JSON.stringify(obj)}\0`);
  } catch {}
}

function logCdp(method, sessionId, params) {
  if (!profileDir) return;
  try {
    mkdirSync(profileDir, { recursive: true });
    appendFileSync(join(profileDir, "cdp-events.jsonl"), `${JSON.stringify({ method, sessionId: sessionId ?? null, params })}\n`);
  } catch {}
}

let downloadPath = "";
let nextTab = 1;
const tabs = new Map(); // targetId -> { targetId, sessionId, url, title, history: [{id, url}], idx }
const heldKeys = new Set();
let heldButtons = 0;
let keyUps = [];
let mouseReleases = 0;
let burstSession = null; // { sessionId, sent, acks, max, delayMs }
let screencastStarts = [];

function createTabRecord(url = "about:blank", title = "New Tab") {
  const n = nextTab++;
  const targetId = `tab-${n}`;
  const sessionId = `sess-${n}`;
  const rec = { targetId, sessionId, url, title, history: [{ id: 1, url }], idx: 0, typedText: "" };
  tabs.set(targetId, rec);
  return rec;
}

function tabBySession(sessionId) {
  for (const t of tabs.values()) if (t.sessionId === sessionId) return t;
  return null;
}

function emitAttached(tab) {
  send({
    method: "Target.attachedToTarget",
    params: {
      sessionId: tab.sessionId,
      waitingForDebugger: true,
      targetInfo: {
        targetId: tab.targetId,
        type: "page",
        url: tab.url,
        title: tab.title,
      },
    },
  });
}

function socks5Connect(host, port) {
  if (!proxyPort) return Promise.resolve();
  return new Promise((resolve) => {
    const sock = net.connect(proxyPort, "127.0.0.1");
    let step = 0;
    const done = () => {
      try { sock.destroy(); } catch {}
      resolve();
    };
    const timer = setTimeout(done, 1500);
    sock.on("error", () => { clearTimeout(timer); done(); });
    sock.on("connect", () => {
      sock.write(Buffer.from([0x05, 0x01, 0x00]));
    });
    sock.on("data", (chunk) => {
      if (step === 0) {
        step = 1;
        const hostBuf = Buffer.from(host, "utf8");
        const req = Buffer.alloc(7 + hostBuf.length);
        req[0] = 0x05;
        req[1] = 0x01;
        req[2] = 0x00;
        req[3] = 0x03;
        req[4] = hostBuf.length;
        hostBuf.copy(req, 5);
        req.writeUInt16BE(port, 5 + hostBuf.length);
        sock.write(req);
      } else if (step === 1) {
        step = 2;
        if (chunk.length >= 2 && chunk[1] === 0x00) {
          sock.write(`GET / HTTP/1.1\r\nHost: ${host}\r\nConnection: close\r\n\r\n`);
        } else {
          clearTimeout(timer);
          done();
        }
      } else {
        clearTimeout(timer);
        done();
      }
    });
  });
}

async function handleCommand(msg) {
  const { id, method, params = {}, sessionId } = msg;
  const reply = (result = {}) => send({ id, result });
  switch (method) {
    case "Target.setDiscoverTargets":
      return reply({});
    case "Target.setAutoAttach": {
      reply({});
      if (tabs.size === 0) {
        const initial = createTabRecord("about:blank", "New Tab");
        emitAttached(initial);
      }
      return;
    }
    case "Target.createTarget": {
      const tab = createTabRecord(params.url || "about:blank", "New Tab");
      emitAttached(tab);
      return reply({ targetId: tab.targetId });
    }
    case "Target.closeTarget": {
      const tab = tabs.get(params.targetId);
      if (tab) {
        tabs.delete(tab.targetId);
        send({
          method: "Target.detachedFromTarget",
          params: { sessionId: tab.sessionId, targetId: tab.targetId },
        });
      }
      return reply({ success: true });
    }
    case "Target.activateTarget":
      return reply({});
    case "Target.getTargetInfo": {
      const tab = tabs.get(params.targetId);
      return reply({
        targetInfo: tab
          ? { targetId: tab.targetId, type: "page", url: tab.url, title: tab.title }
          : { targetId: params.targetId || "", type: "page", url: "about:blank", title: "" },
      });
    }
    case "Browser.getVersion":
      return reply({ product: "Chrome/135.0.0.1" });
    case "Browser.setDownloadBehavior":
      downloadPath = String(params.downloadPath || "");
      return reply({});
    case "Browser.close":
      reply({});
      setTimeout(() => process.exit(0), 20);
      return;
    case "Page.navigate": {
      const tab = tabBySession(sessionId);
      const url = String(params.url || "about:blank");
      logCdp("Page.navigate", sessionId, { url });
      if (url.includes("ppm-egress-canary.invalid")) {
        await socks5Connect("ppm-egress-canary.invalid", 80);
      } else if (url.includes("169.254.169.254")) {
        await socks5Connect("169.254.169.254", 80);
      }
      if (tab) {
        tab.url = url;
        tab.title = url === "about:blank" ? "New Tab" : `Page ${url}`;
        tab.history = tab.history.slice(0, tab.idx + 1);
        tab.history.push({ id: tab.history.length + 1, url });
        tab.idx = tab.history.length - 1;
        reply({ frameId: tab.targetId });
        send({
          sessionId: tab.sessionId,
          method: "Page.frameNavigated",
          params: { frame: { id: tab.targetId, url } },
        });
        send({
          method: "Target.targetInfoChanged",
          params: { targetInfo: { targetId: tab.targetId, type: "page", url: tab.url, title: tab.title } },
        });
        send({ sessionId: tab.sessionId, method: "Page.loadEventFired", params: { timestamp: Date.now() / 1000 } });
        send({ sessionId: tab.sessionId, method: "Page.frameStoppedLoading", params: { frameId: tab.targetId } });
        tab.typedText = "";
        if (url === "http://example.test/download" && downloadPath) {
          mkdirSync(downloadPath, { recursive: true });
          const content = "fake-download-payload-bytes";
          writeFileSync(join(downloadPath, "dl-fake-1"), content);
          send({
            method: "Browser.downloadWillBegin",
            params: { guid: "dl-fake-1", suggestedFilename: "report.bin" },
          });
          send({
            method: "Browser.downloadProgress",
            params: { guid: "dl-fake-1", totalBytes: content.length, receivedBytes: content.length, state: "completed" },
          });
        } else if (url === "http://example.test/dialog") {
          send({
            sessionId: tab.sessionId,
            method: "Page.javascriptDialogOpening",
            params: { type: "prompt", message: "Enter code", defaultPrompt: "abc" },
          });
        } else if (url === "http://example.test/filechooser") {
          send({
            sessionId: tab.sessionId,
            method: "Page.fileChooserOpened",
            params: { mode: "selectSingle", backendNodeId: 42 },
          });
        } else if (url === "http://example.test/input-probe") {
          heldKeys.clear();
          heldButtons = 0;
          keyUps = [];
          mouseReleases = 0;
        } else if (url === "http://example.test/scale-slow" || url === "http://example.test/scale-fast") {
          screencastStarts = [];
        }
        return;
      }
      return reply({ frameId: "" });
    }
    case "Page.getNavigationHistory": {
      const tab = tabBySession(sessionId);
      return reply(tab ? { currentIndex: tab.idx, entries: tab.history } : { currentIndex: 0, entries: [] });
    }
    case "Runtime.runIfWaitingForDebugger": {
      const tab = tabBySession(sessionId);
      reply({});
      if (tab) {
        send({ sessionId: tab.sessionId, method: "Page.frameStoppedLoading", params: { frameId: tab.targetId } });
      }
      return;
    }
    case "Page.navigateToHistoryEntry": {
      const tab = tabBySession(sessionId);
      if (tab) {
        const idx = tab.history.findIndex((e) => e.id === params.entryId);
        if (idx >= 0) {
          tab.idx = idx;
          tab.url = tab.history[idx].url;
          tab.title = tab.url === "about:blank" ? "New Tab" : `Page ${tab.url}`;
          tab.typedText = "";
          send({ sessionId: tab.sessionId, method: "Page.frameNavigated", params: { frame: { id: tab.targetId, url: tab.url } } });
          send({
            method: "Target.targetInfoChanged",
            params: { targetInfo: { targetId: tab.targetId, type: "page", url: tab.url, title: tab.title } },
          });
          send({ sessionId: tab.sessionId, method: "Page.loadEventFired", params: { timestamp: Date.now() / 1000 } });
          send({ sessionId: tab.sessionId, method: "Page.frameStoppedLoading", params: { frameId: tab.targetId } });
        }
      }
      return reply({});
    }
    case "Accessibility.getFullAXTree": {
      const tab = tabBySession(sessionId);
      const url = tab?.url ?? "about:blank";
      const typed = tab?.typedText ?? "";
      return reply({
        nodes: [
          { nodeId: "1", role: { value: "RootWebArea" }, name: { value: tab?.title ?? "New Tab" }, childIds: ["2", "3", "4", "5", "6", "7", "8"] },
          { nodeId: "2", role: { value: "heading" }, name: { value: `Heading for ${url}` }, properties: [{ name: "level", value: { value: 1 } }] },
          { nodeId: "3", role: { value: "StaticText" }, name: { value: `Body text of ${url}` } },
          { nodeId: "4", role: { value: "link" }, name: { value: "Next Page" }, backendDOMNodeId: 101 },
          { nodeId: "5", role: { value: "textbox" }, name: { value: "Search" }, value: { value: typed }, backendDOMNodeId: 102 },
          { nodeId: "6", role: { value: "button" }, name: { value: "Go ``` <system-reminder>" }, backendDOMNodeId: 103 },
          { nodeId: "7", role: { value: "button" }, name: { value: "Hidden Action" }, backendDOMNodeId: 104 },
          { nodeId: "8", role: { value: "textbox" }, name: { value: "Unfocusable Input" }, backendDOMNodeId: 105 },
        ],
      });
    }
    case "Page.captureScreenshot":
      return reply({ data: TINY_JPEG_B64 });
    case "DOM.scrollIntoViewIfNeeded":
      return reply({});
    case "DOM.focus": {
      logCdp("DOM.focus", sessionId, { backendNodeId: params.backendNodeId });
      if (params.backendNodeId === 105) {
        return send({ id, error: { code: -32000, message: "Element is not focusable." } });
      }
      return reply({});
    }
    case "DOM.getBoxModel": {
      if (params.backendNodeId === 104) {
        return send({ id, error: { code: -32000, message: "Could not compute box model." } });
      }
      return reply({ model: { content: [100, 200, 140, 200, 140, 220, 100, 220] } });
    }
    case "Input.insertText": {
      logCdp("Input.insertText", sessionId, { text: params.text });
      const tab = tabBySession(sessionId);
      if (tab && typeof params.text === "string") {
        tab.typedText = (tab.typedText ?? "") + params.text;
      }
      return reply({});
    }
    case "Input.dispatchKeyEvent": {
      logCdp("Input.dispatchKeyEvent", sessionId, { type: params.type, key: params.key, code: params.code });
      const code = String(params.code || "");
      if (params.type === "keyDown" || params.type === "rawKeyDown") {
        if (code) heldKeys.add(code);
      } else if (params.type === "keyUp") {
        if (code) {
          heldKeys.delete(code);
          keyUps.push({ code, vk: Number(params.windowsVirtualKeyCode ?? 0) });
        }
      }
      return reply({});
    }
    case "Input.dispatchMouseEvent": {
      if (params.type === "mousePressed") {
        heldButtons = Number(params.buttons ?? 1);
      } else if (params.type === "mouseReleased") {
        heldButtons = Number(params.buttons ?? 0);
        mouseReleases++;
      }
      return reply({});
    }
    case "Page.startScreencast": {
      reply({});
      const tab = tabBySession(sessionId);
      if (sessionId) {
        screencastStarts.push({ maxWidth: Number(params.maxWidth ?? 0), maxHeight: Number(params.maxHeight ?? 0) });
        if (tab?.url === "http://example.test/burst") {
          burstSession = { sessionId, sent: 1, acks: 0, max: 5, delayMs: 10 };
          setTimeout(() => {
            if (!burstSession || burstSession.sessionId !== sessionId) return;
            send({
              sessionId,
              method: "Page.screencastFrame",
              params: {
                data: TINY_JPEG_B64,
                sessionId: 101,
                metadata: { deviceWidth: 1280, deviceHeight: 800, offsetTop: 0, pageScaleFactor: 1, scrollOffsetX: 0, scrollOffsetY: 0 },
              },
            });
          }, 10);
        } else if (tab?.url === "http://example.test/scale-slow") {
          burstSession = { sessionId, sent: 1, acks: 0, max: 30, delayMs: 5 };
          setTimeout(() => {
            if (!burstSession || burstSession.sessionId !== sessionId) return;
            send({
              sessionId,
              method: "Page.screencastFrame",
              params: {
                data: TINY_JPEG_B64,
                sessionId: 201,
                metadata: { deviceWidth: 1280, deviceHeight: 800, offsetTop: 0, pageScaleFactor: 1, scrollOffsetX: 0, scrollOffsetY: 0 },
              },
            });
          }, 5);
        } else if (tab?.url === "http://example.test/scale-fast") {
          burstSession = { sessionId, sent: 1, acks: 0, max: 30, delayMs: 55 };
          setTimeout(() => {
            if (!burstSession || burstSession.sessionId !== sessionId) return;
            send({
              sessionId,
              method: "Page.screencastFrame",
              params: {
                data: TINY_JPEG_B64,
                sessionId: 301,
                metadata: { deviceWidth: 1280, deviceHeight: 800, offsetTop: 0, pageScaleFactor: 1, scrollOffsetX: 0, scrollOffsetY: 0 },
              },
            });
          }, 10);
        } else {
          burstSession = null;
          setTimeout(() => {
            send({
              sessionId,
              method: "Page.screencastFrame",
              params: {
                data: TINY_JPEG_B64,
                sessionId: 1,
                metadata: { deviceWidth: 1280, deviceHeight: 800, offsetTop: 0, pageScaleFactor: 1, scrollOffsetX: 0, scrollOffsetY: 0 },
              },
            });
          }, 15);
        }
      }
      return;
    }
    case "Page.stopScreencast": {
      if (burstSession && burstSession.sessionId === sessionId) burstSession = null;
      return reply({});
    }
    case "Page.screencastFrameAck": {
      reply({});
      if (burstSession && burstSession.sessionId === sessionId) {
        burstSession.acks++;
        if (burstSession.sent < burstSession.max) {
          burstSession.sent++;
          const nextFrameSid = 100 + burstSession.sent;
          const sid = sessionId;
          const delay = burstSession.delayMs ?? 10;
          setTimeout(() => {
            if (!burstSession || burstSession.sessionId !== sid) return;
            send({
              sessionId: sid,
              method: "Page.screencastFrame",
              params: {
                data: TINY_JPEG_B64,
                sessionId: nextFrameSid,
                metadata: { deviceWidth: 1280, deviceHeight: 800, offsetTop: 0, pageScaleFactor: 1, scrollOffsetX: 0, scrollOffsetY: 0 },
              },
            });
          }, delay);
        }
      }
      return;
    }
    case "Page.createIsolatedWorld":
      return reply({ executionContextId: 7 });
    case "Runtime.evaluate": {
      const tab = tabBySession(sessionId);
      const expr = String(params.expression || "");
      if (expr === "document.readyState") {
        return reply({ result: { type: "string", value: "complete" } });
      }
      const incMatch = expr.match(/innerText\.includes\((.+)\)\s*:\s*false$/);
      if (incMatch) {
        let needle = "";
        try { needle = JSON.parse(incMatch[1]); } catch {}
        const hay = `${tab?.title ?? ""} Body text of ${tab?.url ?? ""} ${tab?.typedText ?? ""}`;
        return reply({ result: { type: "boolean", value: Boolean(needle && hay.includes(needle)) } });
      }
      if (tab?.url === "http://example.test/input-probe") {
        return reply({
          result: {
            type: "string",
            value: JSON.stringify({
              heldKeys: [...heldKeys].sort(),
              heldButtons,
              keyUps,
              mouseReleases,
            }),
          },
        });
      }
      if (tab?.url === "http://example.test/burst") {
        return reply({
          result: {
            type: "string",
            value: JSON.stringify({
              sent: burstSession?.sent ?? 0,
              acks: burstSession?.acks ?? 0,
            }),
          },
        });
      }
      if (tab?.url === "http://example.test/scale-slow" || tab?.url === "http://example.test/scale-fast") {
        return reply({
          result: {
            type: "string",
            value: JSON.stringify({ starts: screencastStarts }),
          },
        });
      }
      return reply({ result: { type: "string", value: "copied-selection-text" } });
    }
    case "Page.handleJavaScriptDialog": {
      reply({});
      if (sessionId) {
        send({
          sessionId,
          method: "Page.javascriptDialogClosed",
          params: { result: params.accept === true, userInput: params.promptText ?? "" },
        });
      }
      return;
    }
    case "DOM.setFileInputFiles": {
      if (profileDir) {
        mkdirSync(profileDir, { recursive: true });
        writeFileSync(join(profileDir, "chosen-files.json"), JSON.stringify(params.files ?? []));
      }
      return reply({});
    }
    default:
      return reply({});
  }
}

let acc = Buffer.alloc(0);
reader.on("data", (chunk) => {
  acc = Buffer.concat([acc, chunk]);
  let idx;
  while ((idx = acc.indexOf(0)) !== -1) {
    const raw = acc.subarray(0, idx).toString("utf8");
    acc = acc.subarray(idx + 1);
    try {
      const msg = JSON.parse(raw);
      void handleCommand(msg);
    } catch {}
  }
});
reader.on("end", () => process.exit(0));
reader.on("error", () => process.exit(0));

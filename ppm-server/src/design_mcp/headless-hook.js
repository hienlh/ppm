(function (cfg) {
  "use strict";
  // Installed before any page script of the design page runs, in the page and in the one hidden
  // frame it creates. The design bridge talks to `window.parent` and ignores everything when it has
  // none, but a page loaded on its own has no parent: the hook gives it a hidden about:blank frame
  // as one, so the page itself stays the only thing the browser loads from the network. The frame
  // is cross-origin to the page (both are sandboxed), so the two halves of the hook talk by
  // postMessage: the frame relays what the bridge posts to it, and posts the check request to
  // the page, where the bridge accepts it because it comes from its parent.
  var win = window;

  if (win !== win.top) {
    if (win.name !== cfg.frame) return;
    win.addEventListener("message", function (e) {
      var d = e.data;
      if (e.source !== win.parent || !d || typeof d !== "object") return;
      if (d.ppm === "design-bridge") win.parent.postMessage({ k: cfg.key, m: d }, "*");
      else if (d.k === cfg.key && d.run) win.parent.postMessage(d.run, "*");
    });
    return;
  }

  var state = { issues: [], ready: null, result: null, failure: null, loaded: false, hookError: "" };
  var helper = null;
  function onBridgeMessage(m) {
    if (!m || typeof m !== "object" || m.ppm !== "design-bridge" || m.nonce !== cfg.nonce) return;
    if (m.type === "ready") {
      if (!state.ready) state.ready = { file: String(m.file || "") };
    } else if (m.type === "issue") {
      if (state.issues.length < 40) {
        state.issues.push({
          kind: String(m.kind),
          message: String(m.message).slice(0, 500),
          source: m.source ? String(m.source).slice(0, 300) : "",
          line: Number(m.line) || 0,
        });
      }
    } else if (m.type === "check-result" && m.requestId === cfg.id) {
      state.result = m.report;
    } else if (m.type === "check-error" && m.requestId === cfg.id) {
      state.failure = String(m.message).slice(0, 300);
    }
  }
  win.addEventListener("message", function (e) {
    var d = e.data;
    if (!helper || e.source !== helper.contentWindow || !d || typeof d !== "object" || d.k !== cfg.key) return;
    onBridgeMessage(d.m);
  });
  function makeHelper() {
    var f = win.document.createElement("iframe");
    f.name = cfg.frame;
    f.style.cssText = "display:none";
    (win.document.documentElement || win.document).appendChild(f);
    return f;
  }
  Object.defineProperty(win, "parent", {
    configurable: true,
    get: function () {
      if (!helper) {
        try {
          helper = makeHelper();
        } catch (e) {
          state.hookError = String((e && e.message) || e);
          throw e;
        }
      }
      return helper.contentWindow;
    },
  });
  win.addEventListener("load", function () { state.loaded = true; });
  Object.defineProperty(win, cfg.key, {
    value: {
      state: state,
      run: function () {
        if (!helper) return false;
        var msg = { ppm: "design-bridge", v: 1, type: "check-run", requestId: cfg.id, screenshot: false };
        helper.contentWindow.postMessage({ k: cfg.key, run: msg }, "*");
        return true;
      },
    },
  });
})

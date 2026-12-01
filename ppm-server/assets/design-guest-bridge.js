(function (window) {
"use strict";
var ppm = (function installBridgeCore(win) {
  const doc = win.document, script = doc.currentScript || doc.querySelector("script[data-ppm-bridge]"), data = script ? script.dataset : {};
  let cssGens = {};
  try {
    const parsed = JSON.parse(data.cssGens || "{}");
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed))
      cssGens = parsed;
  } catch (e) {
    cssGens = {};
  }
  const nonce = data.nonce && /^[A-Za-z0-9_-]{16,64}$/.test(data.nonce) ? data.nonce : null, boot = {
    nonce,
    gen: data.gen || "",
    cssGens,
    file: data.file || "",
    instrumented: data.instrumented === "1"
  };
  if (script && script.parentNode)
    script.parentNode.removeChild(script);
  const parent = win.parent, handlers = new Map;
  let issues = 0;
  function post(type, payload) {
    const message = Object.assign({}, payload || {}, { ppm: "design-bridge", v: 1, nonce, type });
    try {
      parent.postMessage(message, "*");
    } catch (e) {}
  }
  function issue(kind, message, source, line) {
    if (issues >= 20)
      return;
    issues++;
    post("issue", { kind, message: String(message).slice(0, 500), source: source ? String(source).slice(0, 1024) : void 0, line });
  }
  win.addEventListener("message", (event) => {
    if (parent === win || event.source !== parent)
      return;
    const m = event.data;
    if (!m || typeof m !== "object" || m.ppm !== "design-bridge" || m.v !== 1 || typeof m.type !== "string")
      return;
    const list = handlers.get(m.type);
    if (!list)
      return;
    for (let i = 0;i < list.length; i++)
      try {
        list[i](m);
      } catch (e) {
        issue("error", "bridge handler " + m.type + ": " + (e && e.message));
      }
  });
  win.addEventListener("error", (event) => {
    const target = event.target;
    if (target && target !== win && target.tagName) {
      issue("resource", "Failed to load <" + target.tagName.toLowerCase() + ">", target.src || target.href || "");
      return;
    }
    const e = event;
    issue("error", e.message || "Script error", e.filename, e.lineno);
  }, !0);
  win.addEventListener("unhandledrejection", (event) => {
    const reason = event.reason;
    issue("rejection", reason && reason.message ? reason.message : String(reason));
  });
  doc.addEventListener("securitypolicyviolation", (event) => {
    issue("csp", event.violatedDirective + " blocked " + (event.blockedURI || "inline"), event.sourceFile, event.lineNumber);
  });
  let scrollTimer = null;
  win.addEventListener("scroll", () => {
    if (scrollTimer !== null)
      return;
    scrollTimer = win.setTimeout(() => {
      scrollTimer = null;
      post("scroll", { x: win.scrollX, y: win.scrollY });
    }, 100);
  }, { passive: !0 });
  const ppm = {
    win,
    doc,
    boot,
    lib: {},
    post,
    issue,
    on(type, handler) {
      const list = handlers.get(type) || [];
      list.push(handler);
      handlers.set(type, list);
    },
    byId(ppmId) {
      if (typeof ppmId !== "number" || !Number.isInteger(ppmId) || ppmId < 0)
        return null;
      return doc.querySelector('[data-ppm-id="' + ppmId + '"]');
    },
    start() {
      const ready = () => {
        post("ready", {
          gen: boot.gen,
          cssGens: boot.cssGens,
          file: boot.file,
          instrumented: boot.instrumented,
          title: String(doc.title || "").slice(0, 200),
          docHeight: doc.documentElement ? doc.documentElement.scrollHeight : 0
        });
      };
      if (doc.readyState === "loading")
        doc.addEventListener("DOMContentLoaded", ready, { once: !0 });
      else
        ready();
    }
  };
  ppm.on("restore-scroll", (m) => {
    const { x, y } = m;
    if (typeof x === "number" && typeof y === "number" && isFinite(x) && isFinite(y))
      win.scrollTo(x, y);
  });
  return ppm;
})(window);
var lib = {"anchorOf": (function anchorOf(el, ppm) {
  const raw = el.getAttribute("data-ppm-id"), id = raw !== null && /^\d{1,10}$/.test(raw) ? parseInt(raw, 10) : NaN;
  return {
    ppmId: Number.isFinite(id) && id <= 2147483647 ? id : null,
    tag: el.localName.toLowerCase(),
    cssPath: ppm.lib.cssPathOf(el),
    quote: ppm.lib.elementQuote(el, ppm.lib.domTreeAccess())
  };
}),
"describeElement": (function describeElement(el, ppm) {
  const anchor = ppm.lib.anchorOf(el, ppm), box = el.getBoundingClientRect(), inert = ppm.doc.implementation.createHTMLDocument("");
  function copy(node, depth) {
    if (node.nodeType === 3) {
      const t = node.nodeValue || "";
      return inert.createTextNode(t.length > 80 ? t.slice(0, 80) + "\u2026" : t);
    }
    if (node.nodeType !== 1)
      return inert.createTextNode("");
    const clone = inert.importNode(node, !1);
    clone.removeAttribute("data-ppm-id");
    const kids = node.childNodes;
    if (depth < 2) {
      for (let i = 0;i < kids.length && i < 20; i++)
        clone.appendChild(copy(kids[i], depth + 1));
      if (kids.length > 20)
        clone.appendChild(inert.createTextNode("\u2026"));
    } else if (kids.length)
      clone.appendChild(inert.createTextNode("\u2026"));
    return clone;
  }
  const gen = /^[0-9a-f]{16}$/.test(ppm.boot.gen) ? ppm.boot.gen : null;
  return {
    ppmId: anchor.ppmId,
    gen,
    file: ppm.boot.file,
    tag: anchor.tag,
    rect: { x: box.left, y: box.top, w: box.width, h: box.height },
    cssPath: anchor.cssPath,
    outerHtml: copy(el, 0).outerHTML.slice(0, 2000),
    text: (el.textContent || "").replace(/\s+/g, " ").trim().slice(0, 500),
    quote: anchor.quote
  };
}),
"diceSimilarity": (function diceSimilarity(a, b) {
  const x = a.replace(/\s+/g, " ").trim().toLowerCase(), y = b.replace(/\s+/g, " ").trim().toLowerCase();
  if (x === y)
    return 1;
  if (x.length < 2 || y.length < 2)
    return 0;
  const counts = new Map;
  for (let i = 0;i < x.length - 1; i++) {
    const g = x.slice(i, i + 2);
    counts.set(g, (counts.get(g) || 0) + 1);
  }
  let shared = 0;
  for (let i = 0;i < y.length - 1; i++) {
    const g = y.slice(i, i + 2), n = counts.get(g) || 0;
    if (n > 0) {
      shared++;
      counts.set(g, n - 1);
    }
  }
  return 2 * shared / (x.length - 1 + (y.length - 1));
}),
"resolveAnchor": (function resolveAnchor(anchor, candidates, currentGen, similarity) {
  if (anchor.ppmId !== null && currentGen !== null && anchor.gen === currentGen)
    for (let i = 0;i < candidates.length; i++) {
      const c = candidates[i];
      if (c.ppmId === anchor.ppmId && c.tag === anchor.tag)
        return { status: "exact", index: i, score: 1 };
    }
  const q = anchor.quote, textless = q.exact === "";
  let best = -1, bestScore = 0;
  for (let i = 0;i < candidates.length; i++) {
    const c = candidates[i];
    if (c.tag !== anchor.tag)
      continue;
    if (textless && c.quote.exact !== "")
      continue;
    let score = textless ? 0.5 * similarity(q.prefix, c.quote.prefix) + 0.5 * similarity(q.suffix, c.quote.suffix) : 0.7 * similarity(q.exact, c.quote.exact) + 0.15 * similarity(q.prefix, c.quote.prefix) + 0.15 * similarity(q.suffix, c.quote.suffix);
    if (anchor.cssPath !== "" && c.cssPath === anchor.cssPath)
      score += 0.05;
    if (score > bestScore) {
      best = i;
      bestScore = score;
    }
  }
  return best >= 0 && bestScore >= 0.55 ? { status: "reanchored", index: best, score: bestScore } : { status: "orphaned", index: -1, score: bestScore };
}),
"createPickerOverlay": (function createPickerOverlay(doc) {
  const host = doc.createElement("ppm-design-overlay");
  host.setAttribute("aria-hidden", "true");
  const props = [
    ["position", "fixed"],
    ["top", "0"],
    ["left", "0"],
    ["width", "0"],
    ["height", "0"],
    ["display", "block"],
    ["overflow", "visible"],
    ["pointer-events", "none"],
    ["z-index", "2147483647"],
    ["margin", "0"],
    ["padding", "0"]
  ];
  for (const [name, value] of props)
    host.style.setProperty(name, value, "important");
  const root = host.attachShadow({ mode: "closed" }), box = (border, fill) => {
    const el = doc.createElement("div");
    el.style.cssText = "position:fixed;display:none;box-sizing:border-box;pointer-events:none;border-radius:2px;border:" + border + ";background:" + fill + ";";
    root.appendChild(el);
    return el;
  }, boxes = {
    outline: box("2px dashed #2563eb", "rgba(37,99,235,0.08)"),
    selection: box("2px solid #2563eb", "rgba(37,99,235,0.14)")
  };
  return {
    host,
    show(which, el) {
      if (!host.isConnected && doc.documentElement)
        doc.documentElement.appendChild(host);
      const b = boxes[which];
      if (!el || !el.isConnected) {
        b.style.display = "none";
        return;
      }
      const r = el.getBoundingClientRect();
      b.style.left = r.left + "px";
      b.style.top = r.top + "px";
      b.style.width = Math.max(2, r.width) + "px";
      b.style.height = Math.max(2, r.height) + "px";
      b.style.display = "block";
    }
  };
}),
"cssPathOf": (function cssPathOf(el) {
  const plainId = /^[A-Za-z][\w-]{0,63}$/, doc = el.ownerDocument, parts = [];
  let cur = el;
  for (let depth = 0;cur && depth < 6; depth++) {
    const tag = cur.localName.toLowerCase();
    if (tag === "html")
      break;
    const id = cur.getAttribute("id");
    if (id && plainId.test(id) && doc.querySelectorAll("#" + id).length === 1) {
      parts.unshift("#" + id);
      break;
    }
    if (tag === "body") {
      parts.unshift("body");
      break;
    }
    let n = 1;
    for (let s = cur.previousElementSibling;s; s = s.previousElementSibling)
      if (s.localName === cur.localName)
        n++;
    parts.unshift(tag + ":nth-of-type(" + n + ")");
    cur = cur.parentElement;
  }
  return parts.join(" > ");
}),
"elementQuote": (function elementQuote(el, acc) {
  const skip = { script: !0, style: !0, template: !0, noscript: !0 }, norm = (s) => s.replace(/\s+/g, " ").trim();
  function collect(node, want, fromEnd) {
    const t = acc.text(node);
    if (t !== null) {
      const cap = want * 2 + 64;
      return t.length <= cap ? t : fromEnd ? t.slice(-cap) : t.slice(0, cap);
    }
    const tag = acc.tag(node);
    if (tag === null || skip[tag])
      return "";
    const kids = acc.children(node);
    let out = "";
    for (let k = 0;k < kids.length; k++) {
      const part = collect(kids[fromEnd ? kids.length - 1 - k : k], want, fromEnd);
      out = fromEnd ? part + out : out + part;
      if (norm(out).length >= want)
        break;
    }
    return " " + out + " ";
  }
  function side(before) {
    let out = "", cur = el;
    for (let depth = 0;depth < 6; depth++) {
      const parent = acc.parent(cur);
      if (parent === null)
        break;
      const kids = acc.children(parent), at = Array.prototype.indexOf.call(kids, cur);
      if (at < 0)
        break;
      for (let i = before ? at - 1 : at + 1;before ? i >= 0 : i < kids.length; i += before ? -1 : 1) {
        const part = collect(kids[i], 32, before);
        out = before ? part + out : out + part;
        if (norm(out).length >= 32)
          break;
      }
      const tag = acc.tag(parent);
      if (norm(out).length >= 32 || tag === null || tag === "body" || tag === "head" || tag === "html")
        break;
      cur = parent;
    }
    const n = norm(out);
    return before ? n.slice(-32) : n.slice(0, 32);
  }
  return { exact: norm(collect(el, 160, !1)).slice(0, 160), prefix: side(!0), suffix: side(!1) };
}),
"domTreeAccess": (function domTreeAccess() {
  return {
    parent: (n) => n.parentNode,
    children: (n) => n.childNodes,
    text: (n) => n.nodeType === 3 ? n.nodeValue || "" : null,
    tag: (n) => n.nodeType === 1 ? n.localName.toLowerCase() : null
  };
})};
for (var name in lib) ppm.lib[name] = lib[name];
var features = [(function installPicker(ppm) {
  const { win, doc } = ppm;
  let on = !1, outlined = null, selected = null, press = null, lastTouchAt = -1 / 0, swallowClicksUntil = -1 / 0, overlay = null;
  function draw() {
    if (!outlined && !selected && !overlay)
      return;
    if (!overlay)
      overlay = ppm.lib.createPickerOverlay(doc);
    overlay.show("outline", on && outlined !== selected ? outlined : null);
    overlay.show("selection", selected);
  }
  let drawQueued = !1;
  function redrawSoon() {
    if (drawQueued || !outlined && !selected)
      return;
    drawQueued = !0;
    const run = () => {
      drawQueued = !1;
      draw();
      if (selected && selected.isConnected)
        ppm.post("select", { el: ppm.lib.describeElement(selected, ppm) });
    };
    if (typeof win.requestAnimationFrame === "function")
      win.requestAnimationFrame(run);
    else
      win.setTimeout(run, 16);
  }
  function pick(target) {
    const el = target;
    if (!el || el.nodeType !== 1 || el === doc.documentElement)
      return null;
    return overlay && el === overlay.host ? null : el;
  }
  function outline(el) {
    if (el === outlined)
      return;
    outlined = el;
    draw();
    if (!el) {
      ppm.post("hover", { el: null });
      return;
    }
    const r = el.getBoundingClientRect();
    ppm.post("hover", { el: { tag: el.localName.toLowerCase(), rect: { x: r.left, y: r.top, w: r.width, h: r.height } } });
  }
  function select(el, openComposer) {
    selected = el;
    outlined = null;
    draw();
    ppm.post(openComposer ? "element-menu" : "select", { el: ppm.lib.describeElement(el, ppm) });
  }
  function disarm() {
    if (press)
      win.clearTimeout(press.timer);
    press = null;
  }
  function setOn(next) {
    on = next;
    if (!on) {
      disarm();
      outlined = null;
      draw();
    }
  }
  const swallow = (event) => {
    if (!on)
      return;
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  win.addEventListener("click", (event) => {
    if (!on)
      return;
    swallow(event);
    const now = Date.now();
    if (now < swallowClicksUntil)
      return;
    const el = pick(event.target);
    if (!el)
      return;
    if (now - lastTouchAt > 800)
      select(el, !1);
    else if (el === outlined)
      select(el, !1);
    else
      outline(el);
  }, !0);
  const swallowed = ["mousedown", "mouseup", "pointerdown", "pointerup", "dblclick", "auxclick", "contextmenu", "submit", "selectstart", "dragstart"];
  for (const type of swallowed)
    win.addEventListener(type, swallow, !0);
  win.addEventListener("mousemove", (event) => {
    if (!on || Date.now() - lastTouchAt < 800)
      return;
    outline(pick(event.target));
  }, { capture: !0, passive: !0 });
  win.addEventListener("touchstart", (event) => {
    if (!on)
      return;
    lastTouchAt = Date.now();
    disarm();
    const target = pick(event.target), t = event.touches && event.touches[0];
    if (!target || event.touches && event.touches.length > 1)
      return;
    const entry = { target, x: t ? t.clientX : 0, y: t ? t.clientY : 0, timer: 0, fired: !1 };
    entry.timer = win.setTimeout(() => {
      entry.fired = !0;
      select(entry.target, !0);
    }, 500);
    press = entry;
  }, { capture: !0, passive: !0 });
  win.addEventListener("touchmove", (event) => {
    const t = event.touches && event.touches[0];
    if (!press || !t)
      return;
    if (Math.abs(t.clientX - press.x) > 10 || Math.abs(t.clientY - press.y) > 10)
      disarm();
  }, { capture: !0, passive: !0 });
  win.addEventListener("touchend", (event) => {
    lastTouchAt = Date.now();
    if (press && press.fired) {
      if (event.cancelable)
        event.preventDefault();
      swallowClicksUntil = lastTouchAt + 800;
    }
    disarm();
  }, { capture: !0, passive: !1 });
  win.addEventListener("touchcancel", disarm, { capture: !0, passive: !0 });
  win.addEventListener("keydown", (event) => {
    if (!on || event.key !== "Escape")
      return;
    event.preventDefault();
    event.stopImmediatePropagation();
    setOn(!1);
    ppm.post("picker-exit");
  }, !0);
  win.addEventListener("scroll", redrawSoon, { capture: !0, passive: !0 });
  win.addEventListener("resize", redrawSoon, { passive: !0 });
  ppm.on("picker", (m) => setOn(m.on === !0));
  ppm.on("select-parent", () => {
    const parent = selected && selected.parentElement;
    if (parent && parent !== doc.documentElement)
      select(parent, !1);
  });
  ppm.on("clear-selection", () => {
    selected = null;
    outlined = null;
    draw();
  });
}),
(function installPins(ppm) {
  const { win, doc } = ppm, gen = /^[0-9a-f]{16}$/.test(ppm.boot.gen) ? ppm.boot.gen : null;
  let pins = [], found = new Map, lastSent = "";
  function resolve(onlyMissing) {
    const byTag = {}, candidates = (tag) => {
      if (byTag[tag])
        return byTag[tag];
      const list = doc.getElementsByTagName(tag), els = [];
      for (let i = 0;i < list.length && els.length < 3000; i++)
        if (list[i].localName.toLowerCase() === tag)
          els.push(list[i]);
      byTag[tag] = { els, infos: els.map((el) => ppm.lib.anchorOf(el, ppm)) };
      return byTag[tag];
    }, next = new Map;
    for (const pin of pins) {
      const a = pin.anchor, prev = found.get(pin.id);
      if (onlyMissing && prev && prev.el && prev.el.isConnected) {
        next.set(pin.id, prev);
        continue;
      }
      const direct = a.ppmId !== null && a.gen !== null && a.gen === gen ? ppm.byId(a.ppmId) : null;
      if (direct && direct.localName.toLowerCase() === a.tag) {
        next.set(pin.id, { el: direct, ppmId: a.ppmId, gen: a.gen, reanchored: !1 });
        continue;
      }
      const c = candidates(a.tag), r = ppm.lib.resolveAnchor(a, c.infos, gen, ppm.lib.diceSimilarity);
      if (r.status === "orphaned") {
        next.set(pin.id, { el: null, ppmId: a.ppmId, gen: a.gen, reanchored: !1 });
        continue;
      }
      const info = c.infos[r.index], movable = info.ppmId !== null && gen !== null && (info.ppmId !== a.ppmId || gen !== a.gen);
      next.set(pin.id, {
        el: c.els[r.index],
        ppmId: movable ? info.ppmId : a.ppmId,
        gen: movable ? gen : a.gen,
        reanchored: movable
      });
    }
    found = next;
    observeElements();
  }
  function report() {
    const out = pins.map((pin) => {
      const f = found.get(pin.id), el = f && f.el && f.el.isConnected ? f.el : null, r = el ? el.getBoundingClientRect() : null;
      return {
        id: pin.id,
        rect: r ? { x: r.left, y: r.top, w: r.width, h: r.height } : null,
        ppmId: f ? f.ppmId : pin.anchor.ppmId,
        gen: f ? f.gen : pin.anchor.gen,
        reanchored: !!(f && f.reanchored)
      };
    }), key = JSON.stringify(out);
    if (key === lastSent)
      return;
    lastSent = key;
    ppm.post("pins-rects", { pins: out });
  }
  let reportQueued = !1;
  function reportSoon() {
    if (reportQueued || pins.length === 0)
      return;
    reportQueued = !0;
    const run = () => {
      reportQueued = !1;
      report();
    };
    if (typeof win.requestAnimationFrame === "function")
      win.requestAnimationFrame(run);
    else
      win.setTimeout(run, 16);
  }
  let resolveTimer = 0;
  function resolveMissingSoon() {
    let missing = !1;
    found.forEach((f) => {
      if (!f.el || !f.el.isConnected)
        missing = !0;
    });
    if (!missing || resolveTimer)
      return;
    resolveTimer = win.setTimeout(() => {
      resolveTimer = 0;
      resolve(!0);
      reportSoon();
    }, 300);
  }
  const resizes = typeof win.ResizeObserver === "function" ? new win.ResizeObserver(reportSoon) : null;
  function observeElements() {
    if (!resizes)
      return;
    resizes.disconnect();
    if (doc.documentElement)
      resizes.observe(doc.documentElement);
    found.forEach((f) => {
      if (f.el)
        resizes.observe(f.el);
    });
  }
  if (typeof win.MutationObserver === "function" && doc.documentElement)
    new win.MutationObserver(() => {
      if (pins.length === 0)
        return;
      reportSoon();
      resolveMissingSoon();
    }).observe(doc.documentElement, { subtree: !0, childList: !0, characterData: !0, attributes: !0 });
  win.addEventListener("scroll", reportSoon, { capture: !0, passive: !0 });
  win.addEventListener("resize", reportSoon, { passive: !0 });
  win.addEventListener("load", reportSoon);
  ppm.on("pins-set", (m) => {
    pins = (Array.isArray(m.pins) ? m.pins.slice(0, 500) : []).filter((p) => p && typeof p.id === "string" && p.anchor && typeof p.anchor.tag === "string" && p.anchor.quote && typeof p.anchor.quote.exact === "string");
    found = new Map;
    lastSent = "";
    resolve(!1);
    if (pins.length === 0)
      ppm.post("pins-rects", { pins: [] });
    else
      reportSoon();
  });
}),
(function installNavGuard(ppm) {
  const { win, doc } = ppm, withoutHash = (href) => href.split("#")[0];
  function report(href) {
    if (!/^javascript:/i.test(href))
      ppm.post("navigate-blocked", { href: String(href).slice(0, 2048) });
  }
  function onLinkActivation(event) {
    const target = event.target;
    if (!target || typeof target.closest !== "function")
      return;
    const link = target.closest("a[href], area[href]");
    if (!link)
      return;
    const raw = link.getAttribute("href") || "";
    let url;
    try {
      url = new URL(raw, doc.baseURI);
    } catch (e) {
      event.preventDefault();
      return;
    }
    if (url.hash && withoutHash(url.href) === withoutHash(win.location.href))
      return;
    event.preventDefault();
    report(url.protocol === "javascript:" ? raw : url.href);
  }
  win.addEventListener("click", onLinkActivation, !0);
  win.addEventListener("auxclick", onLinkActivation, !0);
  const navigation = win.navigation;
  if (navigation && typeof navigation.addEventListener === "function")
    navigation.addEventListener("navigate", (event) => {
      const e = event;
      if (!e.cancelable || e.hashChange || !e.destination || e.destination.sameDocument)
        return;
      if (e.destination.url === win.location.href)
        return;
      e.preventDefault();
      report(e.destination.url);
    });
})];
for (var i = 0; i < features.length; i++) {
  try { features[i](ppm); } catch (e) { ppm.issue("error", "bridge feature failed: " + (e && e.message)); }
}
ppm.start();
})(window);
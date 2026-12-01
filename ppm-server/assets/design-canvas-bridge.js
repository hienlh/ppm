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
var lib = {"elementQuote": (function elementQuote(el, acc) {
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
"anchorOf": (function anchorOf(el, ppm) {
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
"parseTranslate": (function parseTranslate(value) {
  const v = String(value == null ? "" : value).trim().toLowerCase();
  if (v === "" || v === "none")
    return { x: 0, y: 0 };
  const parts = v.split(/\s+/);
  if (parts.length > 3)
    return null;
  const nums = [];
  for (let i = 0;i < parts.length; i++) {
    const m = /^(-?(?:\d+\.?\d*|\.\d+)(?:e-?\d+)?)(px)?$/.exec(parts[i]);
    if (!m)
      return null;
    const n = Number(m[1]);
    if (!Number.isFinite(n) || !m[2] && n !== 0)
      return null;
    nums.push(n);
  }
  if (nums.length === 3 && nums[2] !== 0)
    return null;
  return { x: nums[0], y: nums.length > 1 ? nums[1] : 0 };
}),
"formatPx": (function formatPx(n) {
  const clamped = Math.max(-20000, Math.min(20000, Number.isFinite(n) ? n : 0)), rounded = Math.round(clamped * 100) / 100;
  return (rounded === 0 ? 0 : rounded) + "px";
}),
"applyDrag": (function applyDrag(start, zone, dx, dy, min) {
  const floor = typeof min === "number" && min > 0 ? min : 1, out = { tx: start.tx, ty: start.ty, w: start.w, h: start.h };
  if (zone === "move") {
    out.tx = start.tx + dx;
    out.ty = start.ty + dy;
    return out;
  }
  if (zone.indexOf("e") >= 0)
    out.w = Math.max(floor, start.w + dx);
  if (zone.indexOf("w") >= 0) {
    out.w = Math.max(floor, start.w - dx);
    out.tx = start.tx + (start.w - out.w);
  }
  if (zone.indexOf("s") >= 0)
    out.h = Math.max(floor, start.h + dy);
  if (zone.indexOf("n") >= 0) {
    out.h = Math.max(floor, start.h - dy);
    out.ty = start.ty + (start.h - out.h);
  }
  return out;
}),
"zoneAt": (function zoneAt(rect, px, py, hit) {
  const half = hit / 2, inside = px >= rect.x && px <= rect.x + rect.w && py >= rect.y && py <= rect.y + rect.h, cx = rect.x + rect.w / 2, cy = rect.y + rect.h / 2;
  if (inside && Math.abs(px - cx) <= rect.w / 4 && Math.abs(py - cy) <= rect.h / 4)
    return "move";
  const { x, y } = rect, r = rect.x + rect.w, b = rect.y + rect.h, points = [
    ["nw", x, y],
    ["ne", r, y],
    ["sw", x, b],
    ["se", r, b],
    ["n", cx, y],
    ["s", cx, b],
    ["w", x, cy],
    ["e", r, cy]
  ];
  for (let i = 0;i < points.length; i++) {
    const p = points[i];
    if (Math.abs(px - p[1]) <= half && Math.abs(py - p[2]) <= half)
      return p[0];
  }
  return inside ? "move" : null;
}),
"createTransformOverlay": (function createTransformOverlay(doc) {
  const host = doc.createElement("ppm-design-handles");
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
  const root = host.attachShadow({ mode: "closed" }), make = (css) => {
    const el = doc.createElement("div");
    el.style.cssText = "position:fixed;display:none;box-sizing:border-box;" + css;
    root.appendChild(el);
    return el;
  }, outline = make("pointer-events:none;border:1.5px solid #2563eb;"), move = make("pointer-events:auto;touch-action:none;cursor:move;background:transparent;"), cursors = {
    nw: "nwse-resize",
    se: "nwse-resize",
    ne: "nesw-resize",
    sw: "nesw-resize",
    n: "ns-resize",
    s: "ns-resize",
    w: "ew-resize",
    e: "ew-resize"
  }, order = ["nw", "ne", "sw", "se", "n", "s", "w", "e"], handles = {};
  for (const zone of order) {
    const area = make("pointer-events:auto;touch-action:none;cursor:" + cursors[zone] + ";"), dot = doc.createElement("div");
    dot.style.cssText = "position:absolute;left:50%;top:50%;box-sizing:border-box;background:#fff;border:1.5px solid #2563eb;border-radius:2px;transform:translate(-50%,-50%);";
    area.appendChild(dot);
    handles[zone] = { area, dot };
  }
  const box = (el, x, y, w, h) => {
    el.style.left = x + "px";
    el.style.top = y + "px";
    el.style.width = Math.max(0, w) + "px";
    el.style.height = Math.max(0, h) + "px";
    el.style.display = "block";
  };
  return {
    host,
    place(rect, hit, scale, zones) {
      if (!host.isConnected && doc.documentElement)
        doc.documentElement.appendChild(host);
      const all = [outline, move].concat(order.map((z) => handles[z].area));
      if (!rect) {
        for (const el of all)
          el.style.display = "none";
        return;
      }
      const s = scale > 0 ? scale : 1;
      box(outline, rect.x, rect.y, rect.w, rect.h);
      outline.style.borderWidth = 1.5 / s + "px";
      if (zones.indexOf("move") >= 0)
        box(move, rect.x, rect.y, rect.w, rect.h);
      else
        move.style.display = "none";
      const cx = rect.x + rect.w / 2, cy = rect.y + rect.h / 2, r = rect.x + rect.w, b = rect.y + rect.h, at = {
        nw: [rect.x, rect.y],
        ne: [r, rect.y],
        sw: [rect.x, b],
        se: [r, b],
        n: [cx, rect.y],
        s: [cx, b],
        w: [rect.x, cy],
        e: [r, cy]
      }, dot = 10 / s;
      for (const zone of order) {
        const h = handles[zone];
        if (zones.indexOf(zone) < 0) {
          h.area.style.display = "none";
          continue;
        }
        box(h.area, at[zone][0] - hit / 2, at[zone][1] - hit / 2, hit, hit);
        h.dot.style.width = dot + "px";
        h.dot.style.height = dot + "px";
        h.dot.style.borderWidth = 1.5 / s + "px";
      }
    }
  };
}),
"createTransformStyle": (function createTransformStyle(win, formatPx, parseTranslate) {
  const PROPS = ["translate", "width", "height"], px = (v, fallback) => /px$/.test(v) && isFinite(parseFloat(v)) ? parseFloat(v) : fallback;
  function save(el) {
    const out = {};
    for (const p of PROPS)
      out[p] = [el.style.getPropertyValue(p), el.style.getPropertyPriority(p)];
    return out;
  }
  function restore(el, saved) {
    for (const p of PROPS) {
      const entry = saved[p];
      if (entry && entry[0])
        el.style.setProperty(p, entry[0], entry[1]);
      else
        el.style.removeProperty(p);
    }
  }
  function props(start, box) {
    const out = {};
    if (box.tx !== start.tx || box.ty !== start.ty)
      out.translate = formatPx(box.tx) + " " + formatPx(box.ty);
    if (box.w !== start.w)
      out.width = formatPx(box.w);
    if (box.h !== start.h)
      out.height = formatPx(box.h);
    return out;
  }
  return {
    measure(el) {
      const cs = win.getComputedStyle(el), t = parseTranslate(cs.getPropertyValue("translate") || el.style.getPropertyValue("translate")), r = el.getBoundingClientRect();
      return { box: { tx: t ? t.x : 0, ty: t ? t.y : 0, w: px(cs.width, r.width), h: px(cs.height, r.height) }, movable: t !== null };
    },
    save,
    restore,
    props,
    apply(el, pending) {
      restore(el, pending.base);
      const next = props(pending.start, pending.box);
      for (const name of Object.keys(next))
        el.style.setProperty(name, next[name]);
    }
  };
}),
"parseCssColor": (function parseCssColor(value) {
  const v = String(value || "").trim().toLowerCase();
  if (v === "transparent")
    return { hex: "000000", alpha: 0 };
  const round = (n) => Math.round(n * 1000) / 1000, hex = /^#([0-9a-f]{3,8})$/.exec(v);
  if (hex) {
    let h = hex[1];
    if (h.length === 3 || h.length === 4)
      h = h.split("").map((c) => c + c).join("");
    if (h.length !== 6 && h.length !== 8)
      return null;
    return { hex: h.slice(0, 6).toUpperCase(), alpha: h.length === 8 ? round(parseInt(h.slice(6), 16) / 255) : 1 };
  }
  const m = /^rgba?\(\s*([^)]*)\)$/.exec(v);
  if (!m)
    return null;
  const parts = m[1].split(/\s*[,/]\s*|\s+/).filter((p) => p !== "");
  if (parts.length < 3 || parts.length > 4)
    return null;
  const channels = [];
  for (let i = 0;i < 3; i++) {
    const p = parts[i], n = p.endsWith("%") ? parseFloat(p) * 2.55 : parseFloat(p);
    if (!isFinite(n))
      return null;
    channels.push(Math.max(0, Math.min(255, Math.round(n))));
  }
  let alpha = 1;
  if (parts.length === 4) {
    const p = parts[3];
    alpha = p.endsWith("%") ? parseFloat(p) / 100 : parseFloat(p);
    if (!isFinite(alpha))
      return null;
    alpha = Math.max(0, Math.min(1, alpha));
  }
  const hexOf = (n) => (n < 16 ? "0" : "") + n.toString(16);
  return { hex: (hexOf(channels[0]) + hexOf(channels[1]) + hexOf(channels[2])).toUpperCase(), alpha: round(alpha) };
}),
"mergeTextRuns": (function mergeTextRuns(runs) {
  const same = (a, b) => !!a.bold === !!b.bold && !!a.italic === !!b.italic && !!a.underline === !!b.underline && a.sizePx === b.sizePx && a.font === b.font && (a.color ? a.color.hex + a.color.alpha : "") === (b.color ? b.color.hex + b.color.alpha : ""), merged = [];
  for (let i = 0;i < runs.length; i++) {
    const run = runs[i], prev = merged[merged.length - 1];
    if (run.text === "" && run.breakLine && prev && !prev.breakLine) {
      prev.breakLine = !0;
      continue;
    }
    if (prev && !prev.breakLine && same(prev, run)) {
      prev.text += run.text;
      if (run.breakLine)
        prev.breakLine = !0;
      continue;
    }
    merged.push(Object.assign({}, run));
  }
  let lineStart = 0;
  for (let i = 0;i < merged.length; i++) {
    const run = merged[i];
    if (i === lineStart)
      run.text = run.text.replace(/^ +/, "");
    if (run.breakLine || i === merged.length - 1) {
      run.text = run.text.replace(/ +$/, "");
      lineStart = i + 1;
    }
  }
  const out = merged.filter((r) => r.text !== "" || r.breakLine);
  while (out.length && out[out.length - 1].text === "")
    out.pop();
  if (out.length)
    delete out[out.length - 1].breakLine;
  return out;
}),
"extractTextRuns": (function extractTextRuns(block, win, colorOf, note) {
  const runs = [], SKIP = /^(script|style|template|noscript|svg|img|canvas|video|audio|iframe|object|embed|input|select|textarea)$/i, INLINE = /^(inline|contents|)$/, styleOf = (el, underline) => {
    const cs = win.getComputedStyle(el), weight = parseInt(cs.fontWeight, 10), run = { text: "" };
    if (cs.fontWeight === "bold" || weight >= 600)
      run.bold = !0;
    if (cs.fontStyle === "italic" || cs.fontStyle.indexOf("oblique") === 0)
      run.italic = !0;
    if (underline)
      run.underline = !0;
    const color = colorOf(cs.color);
    if (color)
      run.color = color;
    const size = parseFloat(cs.fontSize);
    if (isFinite(size) && size > 0)
      run.sizePx = size;
    const family = (cs.fontFamily.split(",")[0] || "").trim().replace(/^["']|["']$/g, "");
    if (family)
      run.font = family;
    return run;
  }, visit = (node, parent, underline) => {
    if (node.nodeType === 3) {
      const cs = win.getComputedStyle(parent);
      if (cs.visibility === "hidden")
        return;
      let text = node.data;
      const transform = cs.textTransform;
      if (transform === "uppercase")
        text = text.toUpperCase();
      else if (transform === "lowercase")
        text = text.toLowerCase();
      if (!(/^pre/.test(cs.whiteSpace) || cs.whiteSpace === "break-spaces")) {
        const last = runs.length ? runs[runs.length - 1] : null;
        text = text.replace(/[\t\n\r\f ]+/g, " ");
        if (last && !last.breakLine && / $/.test(last.text) && text.charAt(0) === " ")
          text = text.slice(1);
        if (text !== "")
          runs.push(Object.assign(styleOf(parent, underline), { text }));
        return;
      }
      const lines = text.split(`
`);
      for (let i = 0;i < lines.length; i++) {
        const run = Object.assign(styleOf(parent, underline), { text: lines[i].replace(/\t/g, "    ") });
        if (i < lines.length - 1)
          run.breakLine = !0;
        runs.push(run);
      }
      return;
    }
    if (node.nodeType !== 1)
      return;
    const el = node, tag = el.tagName.toLowerCase();
    if (tag === "br") {
      runs.push({ text: "", breakLine: !0 });
      return;
    }
    if (SKIP.test(tag))
      return;
    const cs = win.getComputedStyle(el);
    if (cs.display === "none" || !INLINE.test(cs.display))
      return;
    if (parseFloat(cs.marginLeft) || parseFloat(cs.marginRight) || parseFloat(cs.paddingLeft) || parseFloat(cs.paddingRight))
      note("spacing around inline text");
    const bg = colorOf(cs.backgroundColor);
    if (bg && bg.alpha > 0)
      note("background behind inline text");
    const under = underline || cs.textDecorationLine.indexOf("underline") >= 0;
    for (let c = el.firstChild;c; c = c.nextSibling)
      visit(c, el, under);
  }, own = win.getComputedStyle(block).textDecorationLine.indexOf("underline") >= 0;
  for (let c = block.firstChild;c; c = c.nextSibling)
    visit(c, block, own);
  return runs;
}),
"cssRotation": (function cssRotation(cs) {
  let deg = 0, pure = !0;
  const m = /^matrix\(([^)]+)\)$/.exec(cs.transform || "");
  if (m) {
    const [a, b, c, d] = m[1].split(",").map(parseFloat);
    deg = Math.atan2(b, a) * 180 / Math.PI;
    if (Math.abs(Math.hypot(a, b) - 1) > 0.01 || Math.abs(Math.hypot(c, d) - 1) > 0.01 || Math.abs(a * d - b * c - 1) > 0.01)
      pure = !1;
  } else if (cs.transform && cs.transform !== "none")
    pure = !1;
  const r = /^(-?[\d.]+)deg$/.exec(cs.rotate || "");
  if (r)
    deg += parseFloat(r[1]);
  else if (cs.rotate && cs.rotate !== "none")
    pure = !1;
  if (cs.scale && cs.scale !== "none" && cs.scale !== "1")
    pure = !1;
  return { deg: Math.round((deg % 360 + 360) % 360 * 100) / 100, pure };
}),
"blockItems": (function blockItems(el, win, box, opacity, colorOf, note, text) {
  const cs = win.getComputedStyle(el), items = [], px = (v) => parseFloat(v) || 0, fade = (c) => c && c.alpha * opacity > 0.01 ? { hex: c.hex, alpha: Math.round(c.alpha * opacity * 1000) / 1000 } : null;
  if (cs.backgroundImage && cs.backgroundImage !== "none")
    note(cs.backgroundImage.indexOf("gradient") >= 0 ? "gradient background" : "background image");
  if (cs.boxShadow && cs.boxShadow !== "none")
    note("box shadow");
  if (cs.filter && cs.filter !== "none")
    note("CSS filter");
  if (cs.mixBlendMode && cs.mixBlendMode !== "normal")
    note("blend mode");
  const drawn = ["top", "right", "bottom", "left"].map((s) => ({
    w: px(cs.getPropertyValue("border-" + s + "-width")),
    style: cs.getPropertyValue("border-" + s + "-style"),
    color: cs.getPropertyValue("border-" + s + "-color")
  })).filter((s) => s.w > 0 && s.style !== "none" && s.style !== "hidden"), uniform = drawn.length === 4 && drawn.every((s) => s.w === drawn[0].w && s.color === drawn[0].color);
  if (drawn.length && !uniform)
    note("border on some sides only");
  const fill = fade(colorOf(cs.backgroundColor)), borderColor = uniform ? fade(colorOf(drawn[0].color)) : null;
  if (fill || borderColor) {
    const shape = Object.assign({ kind: "shape" }, box);
    if (fill)
      shape.fill = fill;
    if (borderColor)
      shape.border = { widthPx: drawn[0].w, color: borderColor };
    const radius = cs.borderTopLeftRadius || "", r = radius.slice(-1) === "%" ? px(radius) * Math.min(box.w, box.h) / 100 : px(radius);
    if (r > 0)
      shape.radiusPx = Math.min(r, Math.min(box.w, box.h) / 2);
    items.push(shape);
  }
  let ownText = !1;
  for (let c = el.firstChild;c && !ownText; c = c.nextSibling)
    if (c.nodeType === 3)
      ownText = /\S/.test(c.data);
    else if (c.nodeType === 1 && !/^(script|style|template|noscript|img|svg|canvas)$/i.test(c.tagName))
      ownText = /^(inline|contents|)$/.test(win.getComputedStyle(c).display) && /\S/.test(c.textContent || "");
  if (!ownText)
    return items;
  const runs = text.mergeTextRuns(text.extractTextRuns(el, win, colorOf, note));
  for (const run of runs)
    if (run.color)
      run.color = fade(run.color) || { hex: run.color.hex, alpha: 0 };
  if (!runs.length)
    return items;
  const inset = {
    l: px(cs.borderLeftWidth) + px(cs.paddingLeft),
    r: px(cs.borderRightWidth) + px(cs.paddingRight),
    t: px(cs.borderTopWidth) + px(cs.paddingTop),
    b: px(cs.borderBottomWidth) + px(cs.paddingBottom)
  }, item = Object.assign({ kind: "text" }, box, {
    x: box.x + inset.l,
    y: box.y + inset.t,
    w: Math.max(1, box.w - inset.l - inset.r),
    h: Math.max(1, box.h - inset.t - inset.b),
    runs
  }), flex = /flex|grid/.test(cs.display), column = flex && /column/.test(cs.flexDirection), main = flex ? cs.justifyContent : "", cross = flex ? cs.alignItems : "", across = column ? cross : main, down = column ? main : cross, ta = cs.textAlign;
  item.align = ta === "center" || across === "center" ? "center" : ta === "right" || ta === "end" && cs.direction !== "rtl" || /flex-end|^end$/.test(across) ? "right" : ta === "justify" ? "justify" : "left";
  item.valign = down === "center" ? "middle" : /flex-end|^end$/.test(down) ? "bottom" : "top";
  if (cs.lineHeight !== "normal" && px(cs.lineHeight) > 0)
    item.lineHeightPx = px(cs.lineHeight);
  if (el.tagName === "LI" && cs.listStyleType !== "none")
    item.bullet = el.parentElement && el.parentElement.tagName === "OL" ? "number" : "bullet";
  items.push(item);
  return items;
}),
"imageDataUrl": (function imageDataUrl(el, win) {
  const doc = win.document, rect = el.getBoundingClientRect(), draw = (img, w, h) => {
    if (!(w > 0 && h > 0))
      return null;
    const scale = Math.min(1, 4096 / Math.max(w, h)), canvas = doc.createElement("canvas");
    canvas.width = Math.max(1, Math.round(w * scale));
    canvas.height = Math.max(1, Math.round(h * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx)
      return null;
    try {
      ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
      return canvas.toDataURL("image/png");
    } catch (e) {
      return null;
    }
  }, load = (src, cors) => new Promise((resolve) => {
    const img = new win.Image;
    if (cors)
      img.crossOrigin = "anonymous";
    img.onload = () => resolve(img);
    img.onerror = () => resolve(null);
    img.src = src;
  }), fromBlob = (blob, vector) => {
    if (blob.type === "image/png" || blob.type === "image/jpeg")
      return new Promise((resolve) => {
        const reader = new FileReader;
        reader.onload = () => resolve(typeof reader.result === "string" ? reader.result : null);
        reader.onerror = () => resolve(null);
        reader.readAsDataURL(blob);
      });
    const url = URL.createObjectURL(blob);
    return load(url, !1).then((img) => {
      URL.revokeObjectURL(url);
      if (!img)
        return null;
      return vector || !img.naturalWidth ? draw(img, rect.width * 2, rect.height * 2) : draw(img, img.naturalWidth, img.naturalHeight);
    });
  }, tag = el.tagName.toLowerCase();
  if (tag === "canvas")
    try {
      return Promise.resolve(el.toDataURL("image/png"));
    } catch (e) {
      return Promise.resolve(null);
    }
  if (tag === "svg") {
    let xml = new XMLSerializer().serializeToString(el);
    if (!/^<svg[^>]*\sxmlns=/.test(xml))
      xml = xml.replace(/^<svg/, '<svg xmlns="http://www.w3.org/2000/svg"');
    return fromBlob(new Blob([xml], { type: "image/svg+xml" }), !0);
  }
  if (tag !== "img")
    return Promise.resolve(null);
  const src = el.currentSrc || el.src;
  if (!src)
    return Promise.resolve(null);
  if (/^data:image\/(png|jpeg);base64,/.test(src))
    return Promise.resolve(src);
  let own = !1;
  try {
    const url = new URL(src, doc.baseURI);
    own = url.protocol === "data:" || url.protocol === "blob:" || url.origin === win.location.origin;
  } catch (e) {
    return Promise.resolve(null);
  }
  if (own)
    return fetch(src).then((res) => res.ok ? res.blob() : null).then((blob) => blob ? fromBlob(blob, blob.type === "image/svg+xml") : null).catch(() => null);
  return load(src, !0).then((img) => img ? draw(img, img.naturalWidth || rect.width * 2, img.naturalHeight || rect.height * 2) : null);
}),
"checkLabel": (function checkLabel(el, withText) {
  let s = el.localName.toLowerCase();
  const id = el.getAttribute("id");
  if (id && /^[\w-]{1,40}$/.test(id))
    s += "#" + id;
  const classes = (el.getAttribute("class") || "").trim().split(/\s+/).filter(Boolean).slice(0, 3);
  for (let i = 0;i < classes.length; i++)
    s += "." + classes[i].slice(0, 30);
  if (!withText)
    return s.slice(0, 80);
  const ppmId = el.getAttribute("data-ppm-id");
  if (ppmId && /^\d{1,10}$/.test(ppmId))
    s += " [data-ppm-id=" + ppmId + "]";
  const text = (el.textContent || "").replace(/\s+/g, " ").trim();
  if (text)
    s += ' "' + (text.length > 40 ? text.slice(0, 40) + "\u2026" : text) + '"';
  return s.slice(0, 200);
}),
"gridImplicitFindings": (function gridImplicitFindings(ppm, add) {
  const { win, doc } = ppm;
  if (!doc.body)
    return;
  const px = (v) => {
    const n = parseFloat(v);
    return isFinite(n) ? n : 0;
  }, label = (el) => ppm.lib.checkLabel(el, !1);
  function sizes(value) {
    if (!value || value === "none" || /subgrid|masonry|repeat\(/.test(value))
      return null;
    const out = [], parts = value.replace(/\[[^\]]*\]/g, " ").trim().split(/\s+/);
    for (let i = 0;i < parts.length; i++) {
      if (!/^-?[\d.]+px$/.test(parts[i]))
        return null;
      out.push(parseFloat(parts[i]));
    }
    return out;
  }
  function split(tracks, gap, contentStart, start, span) {
    let before = 0, pos = contentStart;
    if (start - contentStart > 1)
      while (before < tracks.length && pos + tracks[before] <= start + 1) {
        pos += tracks[before] + gap;
        before++;
      }
    let explicit = 0, width = 0;
    if (span > 0.5)
      for (let i = before;i < tracks.length; i++) {
        const next = width + (explicit ? gap : 0) + tracks[i];
        if (next > span + 1)
          break;
        width = next;
        explicit++;
      }
    return { before, explicit, after: tracks.length - before - explicit };
  }
  function explicitArea(grid, cs) {
    const prev = grid.style.getPropertyValue("position"), prevPriority = grid.style.getPropertyPriority("position"), moved = cs.position === "static";
    if (moved)
      grid.style.setProperty("position", "relative", "important");
    const probe = doc.createElement("ppm-design-probe"), props = [
      ["position", "absolute"],
      ["display", "block"],
      ["inset", "0"],
      ["margin", "0"],
      ["padding", "0"],
      ["border", "0"],
      ["grid-column", "1 / -1"],
      ["grid-row", "1 / -1"],
      ["visibility", "hidden"],
      ["pointer-events", "none"]
    ];
    for (let i = 0;i < props.length; i++)
      probe.style.setProperty(props[i][0], props[i][1], "important");
    grid.appendChild(probe);
    const rect = probe.getBoundingClientRect();
    grid.removeChild(probe);
    if (moved)
      if (prev)
        grid.style.setProperty("position", prev, prevPriority);
      else
        grid.style.removeProperty("position");
    return rect;
  }
  function items(grid) {
    const out = [], kids = grid.children;
    for (let i = 0;i < kids.length; i++) {
      const s = win.getComputedStyle(kids[i]);
      if (s.display === "contents") {
        out.push.apply(out, items(kids[i]));
        continue;
      }
      if (s.display === "none" || s.position === "absolute" || s.position === "fixed")
        continue;
      out.push(kids[i]);
    }
    return out;
  }
  function placement(el) {
    const s = win.getComputedStyle(el), line = (a, b) => b === "auto" ? a : a + " / " + b, parts = [];
    if (s.gridColumnStart !== "auto" || s.gridColumnEnd !== "auto")
      parts.push("grid-column: " + line(s.gridColumnStart, s.gridColumnEnd));
    if (s.gridRowStart !== "auto" || s.gridRowEnd !== "auto")
      parts.push("grid-row: " + line(s.gridRowStart, s.gridRowEnd));
    return parts.join("; ");
  }
  const all = doc.body.getElementsByTagName("*"), grids = [];
  for (let i = 0;i < all.length && i < 8000; i++) {
    const d = win.getComputedStyle(all[i]).display;
    if (d === "grid" || d === "inline-grid")
      grids.push(all[i]);
  }
  for (let g = 0;g < grids.length; g++) {
    const grid = grids[g], cs = win.getComputedStyle(grid), cols = sizes(cs.gridTemplateColumns), rows = sizes(cs.gridTemplateRows);
    if (!cols || !rows || !grid.getClientRects().length)
      continue;
    const area = explicitArea(grid, cs), box = grid.getBoundingClientRect(), colSplit = split(cols, px(cs.columnGap), box.left + px(cs.borderLeftWidth) + px(cs.paddingLeft) - grid.scrollLeft, area.left, area.width), rowSplit = split(rows, px(cs.rowGap), box.top + px(cs.borderTopWidth) + px(cs.paddingTop) - grid.scrollTop, area.top, area.height), flowColumn = cs.gridAutoFlow.indexOf("column") >= 0, areas = !!cs.gridTemplateAreas && cs.gridTemplateAreas !== "none", axes = [
      { name: "column", prop: "grid-template-columns", s: colSplit, lo: area.left, hi: area.right, x: !0 },
      { name: "row", prop: "grid-template-rows", s: rowSplit, lo: area.top, hi: area.bottom, x: !1 }
    ];
    for (let a = 0;a < axes.length; a++) {
      const axis = axes[a], implicit = axis.s.before + axis.s.after, alongFlow = axis.x === flowColumn;
      if (axis.s.explicit === 0 || implicit === 0 || alongFlow && !areas)
        continue;
      const list = items(grid), pushed = [], fixed = [];
      for (let i = 0;i < list.length; i++) {
        const r = list[i].getBoundingClientRect(), mid = axis.x ? r.left + r.width / 2 : r.top + r.height / 2;
        if (mid < axis.lo - 1 || mid > axis.hi + 1)
          pushed.push(list[i]);
        else if (placement(list[i]))
          fixed.push(list[i]);
      }
      const named = pushed.slice(0, 3).map((el) => label(el) + (placement(el) ? " (" + placement(el) + ")" : "")).join(", "), plural = (n) => n + " " + axis.name + (n === 1 ? "" : "s");
      let message = axis.prop + " defines " + plural(axis.s.explicit) + ", but " + plural(implicit) + " were added implicitly";
      if (pushed.length)
        message += " for " + named + (pushed.length > 3 ? " and " + (pushed.length - 3) + " more" : "");
      message += ".";
      if (fixed.length)
        message += " Placed first: " + fixed.slice(0, 2).map((el) => label(el) + " (" + placement(el) + ")").join(", ") + ".";
      const advice = " Give the pushed items an explicit grid-" + axis.name + " or fix the template.";
      if (message.length + advice.length <= 300)
        message += advice;
      add("implicit-grid", message.length > 300 ? message.slice(0, 299) + "\u2026" : message, grid);
    }
  }
}),
"boxFindings": (function boxFindings(ppm, add) {
  const { win, doc } = ppm, de = doc.documentElement, body = doc.body;
  if (!de || !body)
    return;
  const SKIP = /^(script|style|template|noscript|br|wbr|option|optgroup|datalist|source|track|param|area|map|ppm-design-overlay|ppm-design-handles|ppm-design-probe)$/i, REPLACED = /^(img|svg|video|canvas|iframe|input|select|textarea|button|progress|meter|embed|object)$/i, vw = de.clientWidth || win.innerWidth, label = (el) => ppm.lib.checkLabel(el, !1), round = (n) => Math.round(n), inside = (list, el) => list.some((p) => p !== el && p.contains(el)), sheetWide = de.scrollWidth;
  if (sheetWide > vw + 1) {
    const hidden = win.getComputedStyle(body).overflowX !== "visible" || win.getComputedStyle(de).overflowX !== "visible";
    add("page-overflow", "The page is " + sheetWide + "px wide in a " + vw + "px viewport, so " + (hidden ? "its right side is cut off (overflow is hidden)." : "it scrolls sideways.") + " Something below is wider than the screen.");
  }
  function ownText(el) {
    for (let n = el.firstChild;n; n = n.nextSibling)
      if (n.nodeType === 3 && /\S/.test(n.nodeValue || ""))
        return !0;
    return !1;
  }
  function scrollsX(el) {
    for (let p = el.parentElement;p && p !== body && p !== de; p = p.parentElement) {
      const o = win.getComputedStyle(p).overflowX;
      if (o === "auto" || o === "scroll")
        return !0;
    }
    return !1;
  }
  function clipper(el) {
    for (let p = el.parentElement;p && p !== body && p !== de; p = p.parentElement) {
      const s = win.getComputedStyle(p), x = s.overflowX === "hidden" || s.overflowX === "clip", y = s.overflowY === "hidden" || s.overflowY === "clip";
      if (s.overflowX === "auto" || s.overflowX === "scroll" || s.overflowY === "auto" || s.overflowY === "scroll")
        return null;
      if (x || y)
        return s.textOverflow === "ellipsis" ? null : { el: p, x, y };
    }
    return null;
  }
  function visuallyHidden(s, r) {
    return (s.position === "absolute" || s.position === "fixed") && (r.width <= 1 || r.height <= 1) && (s.overflow !== "visible" || s.clip !== "auto" && !!s.clip || s.clipPath !== "none");
  }
  const collapsed = [], offscreen = [], clipped = [], parents = [], all = body.getElementsByTagName("*");
  for (let i = 0;i < all.length && i < 8000; i++) {
    const el = all[i];
    if (SKIP.test(el.localName) || el.ownerSVGElement)
      continue;
    const s = win.getComputedStyle(el);
    if (s.display === "none" || s.display === "contents" || s.visibility !== "visible" || !el.getClientRects().length)
      continue;
    if (el.children.length >= 2 && el.children.length <= 60 && s.display !== "grid" && s.display !== "inline-grid")
      parents.push(el);
    const r = el.getBoundingClientRect(), text = ownText(el);
    if ((text || REPLACED.test(el.localName)) && (r.width < 4 || r.height < 4) && parseFloat(s.opacity) > 0 && !visuallyHidden(s, r) && !inside(collapsed, el)) {
      collapsed.push(el);
      add("collapsed", "Rendered " + round(r.width) + "x" + round(r.height) + "px although it has " + (text ? "text" : "content") + ", so it is invisible. Something squeezes it: a width/height, flex-shrink, min-width or an empty track.", el);
      continue;
    }
    const pastRight = r.left < vw - 1 && r.right > vw + 1, pastLeft = r.left < -1 && r.right > 1;
    if ((pastRight || pastLeft) && r.width > 4 && !inside(offscreen, el) && !scrollsX(el)) {
      offscreen.push(el);
      add("offscreen", pastRight ? "Runs " + round(r.right - vw) + "px past the right edge of the " + vw + "px viewport (x " + round(r.left) + " to " + round(r.right) + ")." : "Starts " + round(-r.left) + "px left of the viewport, so its left part is not visible.", el);
      continue;
    }
    if (text && r.width >= 4 && r.height >= 4 && !inside(clipped, el)) {
      const c = clipper(el);
      if (c) {
        const b = c.el.getBoundingClientRect(), hitsX = r.right > b.left && r.left < b.right, hitsY = r.bottom > b.top && r.top < b.bottom, outX = c.x ? Math.max(b.left - r.left, r.right - b.right, 0) : 0, outY = c.y ? Math.max(b.top - r.top, r.bottom - b.bottom, 0) : 0;
        if (hitsX && hitsY && (outX > 2 || outY > 2)) {
          clipped.push(el);
          add("clipped", "Its text is cut off by " + label(c.el) + " (overflow hidden): " + round(Math.max(outX, outY)) + "px of it is outside that box. Let the box grow, or make the content fit.", el);
        }
      }
    }
  }
  function flowBlock(el) {
    const s = win.getComputedStyle(el), inline = /^inline/.test(s.display) && s.display !== "inline-block" && s.display !== "inline-flex";
    if (s.display === "none" || s.display === "contents" || inline)
      return null;
    if (s.float !== "none" || s.transform !== "none")
      return null;
    if (s.position !== "static" && s.position !== "relative")
      return null;
    if (s.position === "relative" && [s.top, s.left, s.right, s.bottom].some((v) => v !== "auto" && parseFloat(v) !== 0))
      return null;
    const r = el.getBoundingClientRect();
    return r.width * r.height >= 16 ? r : null;
  }
  for (let p = 0;p < parents.length; p++) {
    const kids = parents[p].children, boxes = [];
    for (let i = 0;i < kids.length; i++) {
      if (SKIP.test(kids[i].localName))
        continue;
      const r = flowBlock(kids[i]);
      if (r)
        boxes.push({ el: kids[i], r });
    }
    for (let i = 1;i < boxes.length; i++)
      for (let j = 0;j < i; j++) {
        const a = boxes[j].r, b = boxes[i].r, w = Math.min(a.right, b.right) - Math.max(a.left, b.left), h = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
        if (w <= 0 || h <= 0)
          continue;
        const share = w * h / Math.min(a.width * a.height, b.width * b.height);
        if (share <= 0.25)
          continue;
        add("overlap", "Overlaps its sibling " + label(boxes[j].el) + " by " + round(share * 100) + "% of the smaller box, although neither is positioned: usually a negative margin or a fixed size that is too small.", boxes[i].el);
        break;
      }
  }
}),
"captureScreenshot": (async function captureScreenshot(ppm, shot) {
  const { win, doc } = ppm, de = doc.documentElement, width = de.clientWidth || win.innerWidth, scale = Math.min(1, 1280 / Math.max(1, width)), paint = (el) => win.getComputedStyle(el).backgroundColor, clear = (c) => !c || c === "transparent" || /rgba\(.*,\s*0\)$/.test(c), bg = !clear(paint(de)) ? paint(de) : doc.body && !clear(paint(doc.body)) ? paint(doc.body) : "#ffffff", marked = [], all = doc.body ? doc.body.getElementsByTagName("*") : [];
  for (let i = 0;i < all.length && i < 8000; i++) {
    const el = all[i];
    if (typeof el.computedStyleMap !== "function")
      break;
    const d = win.getComputedStyle(el).display;
    if (d !== "grid" && d !== "inline-grid")
      continue;
    const map = el.computedStyleMap();
    el.setAttribute("data-ppm-shot-grid", String(map.get("grid-template-columns")) + "|" + String(map.get("grid-template-rows")));
    marked.push(el);
  }
  const restoreTemplate = (clone) => {
    const c = clone;
    if (c.nodeType !== 1 || !c.hasAttribute("data-ppm-shot-grid"))
      return;
    const parts = (c.getAttribute("data-ppm-shot-grid") || "").split("|");
    c.removeAttribute("data-ppm-shot-grid");
    if (parts[0] && parts[0] !== "none")
      c.style.setProperty("grid-template-columns", parts[0]);
    if (parts[1] && parts[1] !== "none")
      c.style.setProperty("grid-template-rows", parts[1]);
  };
  let rendered;
  try {
    const context = await shot.createContext(de, {
      scale,
      backgroundColor: bg,
      timeout: 6000,
      onCloneEachNode: restoreTemplate,
      filter: (node) => !(node.localName && /^ppm-design-/.test(node.localName))
    });
    context.sandbox = { contentWindow: null, remove() {} };
    try {
      rendered = await shot.domToCanvas(context);
    } finally {
      try {
        shot.destroyContext(context);
      } catch (e) {}
    }
  } finally {
    for (let i = 0;i < marked.length; i++)
      marked[i].removeAttribute("data-ppm-shot-grid");
  }
  const notes = ["Re-drawn from the page's DOM; web fonts and images from CDNs may look different."];
  let w = rendered.width, h = Math.min(rendered.height, 2400);
  if (rendered.height > 2400)
    notes.push("Only the top " + Math.round(2400 / scale) + "px of the page are shown.");
  for (let attempt = 0;attempt < 4; attempt++) {
    const out = doc.createElement("canvas");
    out.width = Math.max(1, Math.round(w));
    out.height = Math.max(1, Math.round(h));
    const ctx = out.getContext("2d");
    if (!ctx)
      throw Error("no 2d canvas");
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, out.width, out.height);
    ctx.drawImage(rendered, 0, 0, rendered.width * (w / rendered.width), rendered.height * (w / rendered.width));
    const qualities = [0.82, 0.68, 0.55, 0.42];
    for (let q = 0;q < qualities.length; q++) {
      const dataUrl = out.toDataURL("image/jpeg", qualities[q]);
      if (Math.floor((dataUrl.length - dataUrl.indexOf(",") - 1) * 3 / 4) <= 409600 && dataUrl.indexOf("data:image/jpeg;base64,") === 0)
        return { dataUrl, width: out.width, height: out.height, note: notes.join(" ") };
    }
    w *= 0.7;
    h *= 0.7;
  }
  throw Error("the screenshot stayed over 400 KB");
})};
for (var name in lib) ppm.lib[name] = lib[name];
var features = [(function installTransform(ppm) {
  const { win, doc, lib } = ppm, ALL = ["move", "nw", "ne", "sw", "se", "n", "s", "w", "e"], SIZE_ONLY = ["se", "s", "e"], { measure, save, restore, props, apply } = lib.createTransformStyle(win, lib.formatPx, lib.parseTranslate);
  let on = !1, scale = 1, target = null, overlay = null, drag = null, nudge = null, lastProposal = null, tick = null;
  function element() {
    if (!target)
      return null;
    const el = ppm.byId(target.ppmId);
    return el && el.localName.toLowerCase() === target.tag ? el : null;
  }
  const rectOf = (el) => {
    const r = el.getBoundingClientRect();
    return { x: r.left, y: r.top, w: r.width, h: r.height };
  };
  let liveQueued = !1, lastLive = "";
  function postLive() {
    liveQueued = !1;
    const el = element();
    if (!on || !target)
      return;
    const p = drag || nudge, payload = { ppmId: target.ppmId, rect: el ? rectOf(el) : null, box: p ? p.box : el ? measure(el).box : null }, key = JSON.stringify(payload);
    if (key === lastLive)
      return;
    lastLive = key;
    ppm.post("transform-live", payload);
  }
  function draw() {
    const el = on ? element() : null;
    if (el && !overlay)
      overlay = lib.createTransformOverlay(doc);
    if (overlay)
      overlay.place(el ? rectOf(el) : null, 44 / scale, scale, el && !measure(el).movable ? SIZE_ONLY : ALL);
    if (liveQueued || !target || !on)
      return;
    liveQueued = !0;
    if (typeof win.requestAnimationFrame === "function")
      win.requestAnimationFrame(postLive);
    else
      win.setTimeout(postLive, 16);
  }
  function propose(p) {
    const changed = props(p.start, p.box);
    if (!target || Object.keys(changed).length === 0)
      return;
    lastProposal = { ppmId: target.ppmId, base: p.base };
    ppm.post("transform-commit", { file: ppm.boot.file, gen: ppm.boot.gen, ppmId: target.ppmId, tag: target.tag, props: changed });
  }
  function flushNudge() {
    const done = nudge;
    nudge = null;
    if (done) {
      win.clearTimeout(done.timer);
      propose(done);
    }
  }
  function revert() {
    const el = element(), p = drag || nudge;
    if (nudge)
      win.clearTimeout(nudge.timer);
    drag = null;
    nudge = null;
    if (!p)
      return !1;
    if (el)
      restore(el, p.base);
    draw();
    return !0;
  }
  function nudgeBy(dx, dy) {
    const el = on && !drag ? element() : null;
    if (!el)
      return;
    if (!nudge) {
      const m = measure(el);
      if (!m.movable)
        return;
      nudge = { start: m.box, box: { tx: m.box.tx, ty: m.box.ty, w: m.box.w, h: m.box.h }, base: save(el), timer: 0 };
    }
    nudge.box.tx += dx;
    nudge.box.ty += dy;
    apply(el, nudge);
    win.clearTimeout(nudge.timer);
    nudge.timer = win.setTimeout(flushNudge, 500);
    draw();
  }
  const onHandles = (event) => on && !!overlay && event.target === overlay.host, consume = (event) => {
    if (event.cancelable)
      event.preventDefault();
    event.stopImmediatePropagation();
  }, listen = (type, fn) => win.addEventListener(type, fn, { capture: !0, passive: !1 });
  listen("pointerdown", (event) => {
    if (!onHandles(event))
      return;
    consume(event);
    const e = event, el = element();
    if (!el || drag || e.pointerType === "mouse" && e.button !== 0)
      return;
    const m = measure(el), zone = lib.zoneAt(rectOf(el), e.clientX, e.clientY, 44 / scale);
    if (!zone || (m.movable ? ALL : SIZE_ONLY).indexOf(zone) < 0)
      return;
    flushNudge();
    win.focus();
    drag = { start: m.box, box: m.box, base: save(el), pointerId: e.pointerId, zone, x: e.clientX, y: e.clientY, moved: !1 };
    try {
      overlay.host.setPointerCapture(e.pointerId);
    } catch (err) {}
  });
  const ours = (event) => {
    const mine = !!drag && event.pointerId === drag.pointerId;
    if (mine || onHandles(event))
      consume(event);
    return mine ? event : null;
  };
  listen("pointermove", (event) => {
    const e = ours(event), el = element();
    if (!e || !drag || !el)
      return;
    drag.box = lib.applyDrag(drag.start, drag.zone, e.clientX - drag.x, e.clientY - drag.y);
    drag.moved = !0;
    apply(el, drag);
    draw();
  });
  listen("pointerup", (event) => {
    if (!ours(event) || !drag)
      return;
    const done = drag;
    drag = null;
    if (done.moved)
      propose(done);
    draw();
  });
  listen("pointercancel", (event) => {
    if (ours(event))
      revert();
  });
  const swallowed = [
    "mousedown",
    "mouseup",
    "mousemove",
    "click",
    "dblclick",
    "auxclick",
    "contextmenu",
    "touchstart",
    "touchmove",
    "touchend",
    "touchcancel",
    "dragstart",
    "selectstart"
  ];
  for (const type of swallowed)
    listen(type, (event) => {
      if (onHandles(event))
        consume(event);
    });
  listen("keydown", (event) => {
    const e = event;
    if (!on || !target)
      return;
    if (e.key === "Escape") {
      if (revert())
        consume(e);
      return;
    }
    const step = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[e.key], t = e.target, editing = !!t && (/^(input|textarea|select)$/i.test(t.tagName || "") || t.isContentEditable === !0);
    if (!step || editing || !element())
      return;
    consume(e);
    nudgeBy(step[0] * (e.shiftKey ? 10 : 1), step[1] * (e.shiftKey ? 10 : 1));
  });
  const redraw = () => {
    if (on && target)
      draw();
  };
  win.addEventListener("scroll", redraw, { capture: !0, passive: !0 });
  win.addEventListener("resize", redraw, { passive: !0 });
  ppm.on("transform-mode", (m) => {
    const next = m.on === !0;
    if (typeof m.scale === "number" && isFinite(m.scale) && m.scale > 0)
      scale = m.scale;
    if (!next)
      revert();
    on = next;
    if (tick !== null)
      win.clearInterval(tick);
    tick = on ? win.setInterval(redraw, 400) : null;
    draw();
  });
  ppm.on("transform-target", (m) => {
    const next = typeof m.ppmId === "number" && typeof m.tag === "string" ? { ppmId: m.ppmId, tag: m.tag } : null;
    if (!next || !target || next.ppmId !== target.ppmId)
      revert();
    target = next;
    draw();
  });
  ppm.on("transform-nudge", (m) => {
    if (typeof m.dx === "number" && typeof m.dy === "number" && isFinite(m.dx + m.dy))
      nudgeBy(m.dx, m.dy);
  });
  ppm.on("transform-cancel", () => {
    const el = lastProposal ? ppm.byId(lastProposal.ppmId) : null;
    if (lastProposal && el)
      restore(el, lastProposal.base);
    lastProposal = null;
    draw();
  });
}),
(function installPicker(ppm) {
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
}),
(function installTweaks(ppm) {
  const { doc, win } = ppm, VAR = /^--[a-zA-Z0-9_-]{1,48}$/, CHARS = /^[A-Za-z0-9 #.,%()-]{1,64}$/, FUNCS = /^(rgba?|hsla?|hwb|lab|lch|oklab|oklch|calc|min|max|clamp|var)$/i, applied = {};
  function safeValue(v) {
    if (typeof v !== "string" || !CHARS.test(v) || v.trim() !== v || v.indexOf("/*") >= 0 || v.indexOf("*/") >= 0)
      return !1;
    let depth = 0;
    for (let i = 0;i < v.length; i++)
      if (v[i] === "(")
        depth++;
      else if (v[i] === ")" && --depth < 0)
        return !1;
    if (depth !== 0)
      return !1;
    const calls = /([A-Za-z-]*)\(/g;
    let m;
    while (m = calls.exec(v))
      if (!FUNCS.test(m[1]))
        return !1;
    return !0;
  }
  function vars(list) {
    if (!Array.isArray(list))
      return [];
    const out = [];
    for (let i = 0;i < list.length && out.length < 24; i++)
      if (typeof list[i] === "string" && VAR.test(list[i]))
        out.push(list[i]);
    return out;
  }
  const root = () => doc.documentElement;
  function winnerOf(name) {
    let winner = "unknown";
    const sheets = doc.styleSheets, walk = (rules, conditional) => {
      for (let i = 0;i < rules.length; i++) {
        const rule = rules[i];
        if (rule.style && typeof rule.selectorText === "string" && rule.style.getPropertyValue(name) !== "") {
          const sel = rule.selectorText.trim().toLowerCase();
          winner = conditional ? "conditional" : sel === ":root" || sel === "html" ? "root" : "other";
        }
        if (rule.cssRules && !rule.style)
          walk(rule.cssRules, !0);
      }
    };
    for (let i = 0;i < sheets.length; i++) {
      const sheet = sheets[i];
      let rules = null;
      try {
        rules = sheet.cssRules;
      } catch (e) {
        winner = "unknown";
        continue;
      }
      const media = sheet.media && sheet.media.mediaText ? sheet.media.mediaText.trim().toLowerCase() : "";
      if (rules)
        walk(rules, media !== "" && media !== "all");
    }
    return winner;
  }
  ppm.on("tweak-set", (m) => {
    const el = root(), values = m.values;
    if (!el || !values || typeof values !== "object")
      return;
    for (const name of Object.keys(values)) {
      const value = values[name];
      if (!VAR.test(name) || !safeValue(value))
        continue;
      el.style.setProperty(name, value, "important");
      applied[name] = !0;
    }
  });
  ppm.on("tweak-reset", (m) => {
    const el = root();
    if (!el)
      return;
    const names = m.vars === void 0 ? Object.keys(applied) : vars(m.vars);
    for (const name of names) {
      if (!applied[name])
        continue;
      el.style.removeProperty(name);
      delete applied[name];
    }
  });
  ppm.on("tweak-read", (m) => {
    const el = root(), values = {}, winners = {};
    if (el) {
      const computed = win.getComputedStyle(el);
      for (const name of vars(m.vars)) {
        values[name] = String(computed.getPropertyValue(name) || "").trim().slice(0, 200);
        winners[name] = winnerOf(name);
      }
    }
    ppm.post("tweak-values", { values, winners });
  });
}),
(function installSlidesExtract(ppm) {
  const { win, doc, lib } = ppm, SKIP = /^(script|style|template|noscript|head|meta|link|title|br|wbr|option|datalist|ppm-design-overlay|ppm-design-handles)$/i, MEDIA = /^(img|svg|canvas)$/i, INLINE = /^(inline|contents|)$/;
  let probe = null;
  function colorOf(value) {
    const parsed = lib.parseCssColor(value);
    if (parsed || !value)
      return parsed;
    try {
      if (!probe) {
        const c = doc.createElement("canvas");
        c.width = c.height = 1;
        probe = c.getContext("2d", { willReadFrequently: !0 });
      }
      if (!probe)
        return null;
      probe.clearRect(0, 0, 1, 1);
      probe.fillStyle = value;
      probe.fillRect(0, 0, 1, 1);
      const d = probe.getImageData(0, 0, 1, 1).data;
      return lib.parseCssColor("rgba(" + d[0] + "," + d[1] + "," + d[2] + "," + d[3] / 255 + ")");
    } catch (e) {
      return null;
    }
  }
  function boxOf(el, f, deg) {
    const r = el.getBoundingClientRect(), he = el, rotated = deg !== 0 && typeof he.offsetWidth === "number", w = rotated ? he.offsetWidth : r.width * f.scale, h = rotated ? he.offsetHeight : r.height * f.scale, cx = (r.left + r.width / 2 - f.left) * f.scale, cy = (r.top + r.height / 2 - f.top) * f.scale;
    return { x: cx - w / 2, y: cy - h / 2, w, h, rotation: deg };
  }
  async function extractSlide(root, f, note) {
    const items = [], onSlide = (b) => b.x < f.w && b.y < f.h && b.x + b.w > 0 && b.y + b.h > 0, stack = [], pushChildren = (el, opacity) => {
      for (let i = el.children.length - 1;i >= 0; i--)
        stack.push({ el: el.children[i], opacity });
    };
    pushChildren(root, 1);
    while (stack.length) {
      const { el, opacity } = stack.pop();
      if (SKIP.test(el.tagName))
        continue;
      const cs = win.getComputedStyle(el);
      if (cs.display === "none")
        continue;
      const op = opacity * (parseFloat(cs.opacity) >= 0 ? parseFloat(cs.opacity) : 1);
      if (op <= 0.01)
        continue;
      const visible = cs.visibility !== "hidden", media = MEDIA.test(el.tagName);
      if (visible && (media || !INLINE.test(cs.display))) {
        const rot = lib.cssRotation(cs);
        if (!rot.pure)
          note("transform other than rotation");
        const box = boxOf(el, f, rot.deg);
        if (!(box.w > 0.5 && box.h > 0.5))
          ;
        else if (!onSlide(box))
          note("element outside the slide, left out");
        else if (items.length >= 600)
          note("element over the per-slide limit, left out");
        else if (media) {
          if (op < 0.99)
            note("image opacity");
          items.push(lib.imageDataUrl(el, win).then((data) => {
            if (data)
              return Object.assign({ kind: "image", data }, box);
            note("image that could not be read");
            return null;
          }));
        } else
          for (const item of lib.blockItems(el, win, box, op, colorOf, note, lib))
            items.push(item);
      }
      if (!media)
        pushChildren(el, op);
    }
    return (await Promise.all(items)).filter((item) => item !== null);
  }
  function backgroundOf(el) {
    for (let node = el;node; node = node.parentElement) {
      const c = colorOf(win.getComputedStyle(node).backgroundColor);
      if (c && c.alpha > 0)
        return c;
    }
    return null;
  }
  async function extractDeck() {
    if (doc.fonts && doc.fonts.ready)
      await doc.fonts.ready;
    let roots = Array.prototype.slice.call(doc.querySelectorAll("section.slide"));
    if (!roots.length)
      roots = Array.prototype.slice.call(doc.querySelectorAll("[data-slide]"));
    const warnings = [], de = doc.documentElement, whole = roots.length === 0, first = whole ? de : roots[0], width = Math.min(5376, whole ? de.clientWidth : first.offsetWidth), height = Math.min(5376, whole ? de.scrollHeight : first.offsetHeight);
    if (whole && de.scrollHeight > 5376)
      warnings.push("The page is taller than a slide can be; everything below 5376px was left out.");
    if (!whole && win.innerWidth < width * 0.9)
      warnings.push("The canvas is narrower than the slides; export from the Slide frame for the exact layout.");
    if (roots.length > 200)
      warnings.push("Only the first 200 slides were exported.");
    if (!(width > 0 && height > 0))
      throw Error("The slides have no size on the canvas");
    const slides = [];
    let imageBytes = 0;
    const list = whole ? [doc.body || de] : roots.slice(0, 200);
    for (let i = 0;i < list.length; i++) {
      const root = list[i], r = (whole ? de : root).getBoundingClientRect(), counts = {}, note = (label) => {
        counts[label] = (counts[label] || 0) + 1;
      }, layoutWidth = whole ? width : root.offsetWidth;
      if (!(r.width > 0 && layoutWidth > 0)) {
        warnings.push("Slide " + (i + 1) + " is hidden on the canvas, so it was exported empty.");
        slides.push({ items: [] });
        continue;
      }
      const frame = { left: r.left, top: r.top, scale: layoutWidth / r.width, w: width, h: height }, items = await extractSlide(root, frame, note);
      for (const item of items)
        if (typeof item.data === "string")
          imageBytes += item.data.length;
      if (imageBytes > 52428800)
        throw Error("The slides' images add up to more than 50 MB");
      const slide = { items }, bg = backgroundOf(root);
      if (bg)
        slide.background = bg;
      const own = win.getComputedStyle(root).backgroundImage;
      if (own && own !== "none")
        note(own.indexOf("gradient") >= 0 ? "gradient slide background" : "slide background image");
      for (const label in counts)
        warnings.push("Slide " + (i + 1) + ": " + label + (counts[label] > 1 ? " (" + counts[label] + "x)" : ""));
      slides.push(slide);
    }
    return { width, height, slides, warnings: warnings.slice(0, 200) };
  }
  ppm.on("slides-extract", (m) => {
    const requestId = m.requestId;
    if (typeof requestId !== "string" || !/^[A-Za-z0-9_-]{8,64}$/.test(requestId))
      return;
    extractDeck().then((deck) => ppm.post("slides-data", { requestId, doc: deck }), (e) => ppm.post("slides-error", { requestId, message: String(e && e.message || e).slice(0, 300) }));
  });
}),
(function installLayoutCheck(ppm) {
  const { win, doc } = ppm;
  let shotLib = null;
  function measure() {
    const findings = [], counts = {}, add = (kind, message, el) => {
      counts[kind] = (counts[kind] || 0) + 1;
      if (findings.length >= 30)
        return;
      const finding = {
        kind,
        message: message.length > 300 ? message.slice(0, 299) + "\u2026" : message
      };
      if (el)
        finding.element = ppm.lib.checkLabel(el, !0);
      findings.push(finding);
    }, rules = [ppm.lib.gridImplicitFindings, ppm.lib.boxFindings];
    for (let i = 0;i < rules.length; i++)
      try {
        rules[i](ppm, add);
      } catch (e) {
        ppm.issue("error", "canvas check rule failed: " + (e && e.message));
      }
    const de = doc.documentElement;
    return {
      viewport: { width: win.innerWidth, height: win.innerHeight },
      page: { width: de ? de.scrollWidth : 0, height: de ? de.scrollHeight : 0 },
      findings,
      counts
    };
  }
  function loadLib(source) {
    if (shotLib)
      return shotLib;
    if (typeof source !== "string" || !source)
      return null;
    const previous = win.modernScreenshot;
    try {
      Function("exports", "module", "define", source).call(win, void 0, void 0, void 0);
      const lib = win.modernScreenshot;
      shotLib = lib && typeof lib.domToCanvas === "function" && typeof lib.createContext === "function" ? lib : null;
    } finally {
      win.modernScreenshot = previous;
    }
    return shotLib;
  }
  ppm.on("check-run", (m) => {
    const requestId = m.requestId;
    if (typeof requestId !== "string" || !/^[A-Za-z0-9_-]{8,64}$/.test(requestId))
      return;
    let report;
    try {
      report = measure();
    } catch (e) {
      ppm.post("check-error", { requestId, message: String(e && e.message || e).slice(0, 300) });
      return;
    }
    if (m.screenshot !== !0) {
      ppm.post("check-result", { requestId, report });
      return;
    }
    let lib = null;
    try {
      lib = loadLib(m.lib);
    } catch (e) {
      report.screenshotNote = "The screenshot library failed to load: " + String(e && e.message || e).slice(0, 200);
    }
    if (!lib) {
      if (!report.screenshotNote)
        report.screenshotNote = "No screenshot: the screenshot library was not available.";
      ppm.post("check-result", { requestId, report });
      return;
    }
    ppm.lib.captureScreenshot(ppm, lib).then((shot) => {
      report.screenshot = { dataUrl: shot.dataUrl, width: shot.width, height: shot.height };
      report.screenshotNote = shot.note;
    }, (e) => {
      report.screenshotNote = "The screenshot failed: " + String(e && e.message || e).slice(0, 200);
    }).then(() => ppm.post("check-result", { requestId, report }));
  });
})];
for (var i = 0; i < features.length; i++) {
  try { features[i](ppm); } catch (e) { ppm.issue("error", "bridge feature failed: " + (e && e.message)); }
}
ppm.start();
})(window);
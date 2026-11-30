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
var lib = {"checkLabel": (function checkLabel(el, withText) {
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
var features = [(function installMemoryStorage(ppm) {
  const win = ppm.win;
  function memoryStorage() {
    const items = new Map, methods = {
      getItem: (key) => items.has(String(key)) ? items.get(String(key)) : null,
      setItem: (key, value) => {
        items.set(String(key), String(value));
      },
      removeItem: (key) => {
        items.delete(String(key));
      },
      clear: () => {
        items.clear();
      },
      key: (index) => {
        const keys = Array.from(items.keys());
        return index >= 0 && index < keys.length ? keys[index] : null;
      }
    };
    return new Proxy({}, {
      get(_target, prop) {
        if (prop === "length")
          return items.size;
        if (typeof prop !== "string")
          return;
        if (Object.prototype.hasOwnProperty.call(methods, prop))
          return methods[prop];
        return items.has(prop) ? items.get(prop) : void 0;
      },
      set(_target, prop, value) {
        if (typeof prop === "string")
          items.set(prop, String(value));
        return !0;
      },
      has(_target, prop) {
        return typeof prop === "string" && (items.has(prop) || Object.prototype.hasOwnProperty.call(methods, prop) || prop === "length");
      },
      deleteProperty(_target, prop) {
        if (typeof prop === "string")
          items.delete(prop);
        return !0;
      },
      ownKeys() {
        return Array.from(items.keys());
      },
      getOwnPropertyDescriptor(_target, prop) {
        if (typeof prop !== "string" || !items.has(prop))
          return;
        return { value: items.get(prop), writable: !0, enumerable: !0, configurable: !0 };
      }
    });
  }
  for (const name of ["localStorage", "sessionStorage"]) {
    let refused = !1;
    try {
      win[name];
    } catch (e) {
      refused = !0;
    }
    if (!refused)
      continue;
    try {
      Object.defineProperty(win, name, { value: memoryStorage(), configurable: !0, enumerable: !0, writable: !1 });
    } catch (e) {}
  }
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
}),
(function installLinkOut(ppm) {
  const { win, doc } = ppm;
  function onLinkActivation(event) {
    if (event.defaultPrevented)
      return;
    if (event.type === "auxclick" && event.button !== 1)
      return;
    const target = event.target;
    if (!target || typeof target.closest !== "function")
      return;
    const link = target.closest("a[href], area[href]");
    if (!link)
      return;
    let url;
    try {
      url = new URL(link.getAttribute("href") || "", doc.baseURI);
    } catch (e) {
      return;
    }
    if (url.protocol !== "http:" && url.protocol !== "https:")
      return;
    const frameTarget = (link.getAttribute("target") || "").toLowerCase();
    if (!(frameTarget !== "" && frameTarget !== "_self" || event.type === "auxclick" || event.ctrlKey || event.metaKey || event.shiftKey) && url.origin === win.location.origin)
      return;
    event.preventDefault();
    ppm.post("open-link", { href: url.href.slice(0, 2048) });
  }
  win.addEventListener("click", onLinkActivation);
  win.addEventListener("auxclick", onLinkActivation);
})];
for (var i = 0; i < features.length; i++) {
  try { features[i](ppm); } catch (e) { ppm.issue("error", "bridge feature failed: " + (e && e.message)); }
}
ppm.start();
})(window);
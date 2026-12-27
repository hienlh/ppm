(async function (cfg) {
  "use strict";
  var probe = window[cfg.key];
  if (!probe) return { error: "The page did not start with the design bridge's check hook." };
  var s = probe.state;
  function until(test, ms) {
    return new Promise(function (resolve) {
      var end = Date.now() + ms;
      (function poll() {
        if (test()) return resolve(true);
        if (Date.now() >= end) return resolve(false);
        setTimeout(poll, 50);
      })();
    });
  }
  if (!(await until(function () { return s.ready; }, cfg.readyMs))) {
    return { error: "The page never reported ready: it did not load, or it is not an HTML page." + (s.hookError ? " Parent frame: " + s.hookError : "") + "" };
  }
  await until(function () { return s.loaded; }, cfg.loadMs);
  await new Promise(function (r) { setTimeout(r, cfg.settleMs); });
  if (!probe.run()) return { error: "The page has no bridge to ask." };
  await until(function () { return s.result || s.failure; }, cfg.checkMs);
  if (s.failure) return { error: "The check failed inside the page: " + s.failure };
  if (!s.result) return { error: "The page did not answer the check in time." };
  return { report: s.result, issues: s.issues, file: s.ready.file };
})

// Keeps one scratch PPM chat open in a real Chrome window so its tab tools (run_in_terminal, read_terminal) have a
// window to act in. The scratch token arrives in SCRATCH_TOKEN and is never printed.
// stdin: "enter" presses Enter in the terminal the chat opened (as the user would); "close" ends it. Five minutes max.
const { chromium } = await import("file:///D:/ppm-wt/ppm518-scratch/pw/node_modules/playwright-core/index.mjs");
const url = process.argv[2];
const browser = await chromium.launch({ executablePath: "C:/Program Files/Google/Chrome/Application/chrome.exe", headless: true });
const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
await context.addInitScript((t) => localStorage.setItem("ppm-auth-token", t), process.env.SCRATCH_TOKEN);
const page = await context.newPage();
await page.goto(url);
await page.waitForTimeout(8000);
console.log("opened", (await page.title()) || "(no title)");
const done = () => browser.close().then(() => process.exit(0));
process.stdin.on("data", async (d) => {
  const s = String(d);
  if (s.includes("enter")) {
    const area = page.locator(".xterm-helper-textarea").last();
    const n = await page.locator(".xterm-helper-textarea").count();
    if (n === 0) { console.log("no terminal on the page"); return; }
    await area.focus();
    await page.keyboard.press("Enter");
    await page.waitForTimeout(2500);
    await page.screenshot({ path: "D:/ppm-wt/ppm518-scratch/terminal-after-enter.png" });
    console.log("pressed enter in terminal (" + n + " on page)");
  }
  if (s.includes("close")) done();
});
setTimeout(done, 300000);

#!/usr/bin/env bun
// Disposable fake Android SDK tools (emulator, adb, avdmanager, sdkmanager) + loopback
// @grpc/grpc-js EmulatorController server for paired p10-android contract tests.
// Never touches real Android SDK, real adb, real phones, or real ~/.android.
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";

const tool = process.argv[2];
const args = process.argv.slice(3);

if (tool === "sdkmanager") {
  if (args.includes("--version")) {
    console.log("12.0");
    process.exit(0);
  }
  process.exit(0);
}

if (tool === "adb") {
  if (args[0] === "version") {
    console.log("Android Debug Bridge version 1.0.41");
    console.log("Version 35.0.2-fake");
    process.exit(0);
  }
  const installIdx = args.indexOf("install");
  if (installIdx >= 0) {
    const serialIdx = args.indexOf("-s");
    const serial = serialIdx >= 0 ? args[serialIdx + 1] : "";
    const apkPath = args[args.length - 1] ?? "";
    if (!serial) {
      console.error("adb: missing -s serial");
      process.exit(1);
    }
    if (!apkPath || !existsSync(apkPath) || statSync(apkPath).size === 0) {
      console.error("Failure [INSTALL_FAILED_INVALID_APK]");
      process.exit(1);
    }
    const name = basename(apkPath);
    const bodyText = readFileSync(apkPath, "utf8");
    if (name.includes("slow-cancel") || bodyText.includes("SLOW_CANCEL")) {
      console.log("Performing Streamed Install");
      await Bun.sleep(30_000);
      process.exit(0);
    }
    if (bodyText.includes("FAIL_ABI")) {
      console.log("Failure [INSTALL_FAILED_NO_MATCHING_ABIS]");
      process.exit(1);
    }
    console.log("Performing Streamed Install");
    console.log("Success");
    process.exit(0);
  }
  process.exit(0);
}

if (tool === "avdmanager") {
  const avdHome = process.env.ANDROID_AVD_HOME || join(process.env.HOME || "/tmp", ".android", "avd");
  if (args[0] === "list" && args[1] === "target") {
    console.log("Available Android targets:");
    process.exit(0);
  }
  if (args[0] === "list" && args[1] === "device") {
    console.log([
      'id: 46 or "pixel_9"',
      "    Name: Pixel 9",
      "    OEM : Google",
      "---------",
      'id: 47 or "tv_1080p"',
      "    Name: Android TV (1080p)",
      "    OEM : Google",
      "    Tag : android-tv",
      "---------",
    ].join("\n"));
    process.exit(0);
  }
  if (args[0] === "create" && args[1] === "avd") {
    const val = (flag) => {
      const i = args.indexOf(flag);
      return i >= 0 ? args[i + 1] : "";
    };
    const name = val("--name");
    const pkg = val("--package");
    const dev = val("--device");
    const abi = val("--abi") || "x86_64";
    if (!name || !pkg || !dev) {
      console.error("missing required flags");
      process.exit(1);
    }
    const dir = join(avdHome, `${name}.avd`);
    mkdirSync(dir, { recursive: true });
    const parts = pkg.split(";");
    const apiPart = parts[1] || "android-35";
    const tagPart = parts[2] || "google_apis";
    const cfg = [
      `AvdId=${name}`,
      `abi.type=${abi}`,
      `tag.id=${tagPart}`,
      `hw.device.name=${dev}`,
      `hw.keyboard=no`,
      `hw.lcd.width=320`,
      `hw.lcd.height=640`,
      `hw.lcd.density=320`,
      `image.sysdir.1=system-images/${apiPart}/${tagPart}/${abi}/`,
      "",
    ].join("\n");
    writeFileSync(join(dir, "config.ini"), cfg);
    writeFileSync(join(avdHome, `${name}.ini`), `avd.ini.encoding=UTF-8\npath=${dir}\ntarget=${apiPart}\n`);
    process.exit(0);
  }
  if (args[0] === "delete" && args[1] === "avd") {
    const i = args.indexOf("--name");
    const name = i >= 0 ? args[i + 1] : "";
    if (!name) process.exit(1);
    rmSync(join(avdHome, `${name}.avd`), { recursive: true, force: true });
    rmSync(join(avdHome, `${name}.ini`), { force: true });
    process.exit(0);
  }
  process.exit(0);
}

if (tool === "emulator") {
  if (args.includes("-version")) {
    console.log("Android emulator version 36.5.10.0 (build_id 123456) (CL:N/A)");
    process.exit(0);
  }
  if (args.includes("-accel-check")) {
    console.log("accel:\n0\nKVM (version 12) is installed and usable.\naccel");
    process.exit(0);
  }

  const avdIdx = args.indexOf("-avd");
  const avdName = avdIdx >= 0 ? args[avdIdx + 1] : "FakeAvd";
  const avdHome = process.env.ANDROID_AVD_HOME || join(process.env.HOME || "/tmp", ".android", "avd");
  const avdDir = join(avdHome, `${avdName}.avd`);
  const runtimeRoot = process.env.XDG_RUNTIME_DIR || "/tmp";
  const runningDir = join(runtimeRoot, "avd", "running");
  mkdirSync(runningDir, { recursive: true });

  console.log(`fake-emulator: starting avd=${avdName}`);
  console.error(`fake-emulator: ready pid=${process.pid}`);

  const grpc = await import("/oracle/node_modules/@grpc/grpc-js/build/src/index.js");
  const protoLoader = await import("/oracle/node_modules/@grpc/proto-loader/build/src/index.js");
  const { emulatorControllerDescriptor } = await import(
    "/oracle/src/services/android/proto/emulator-controller-descriptor.ts"
  );

  const def = protoLoader.fromJSON(emulatorControllerDescriptor, {
    keepCase: true,
    longs: String,
    enums: String,
    defaults: true,
    oneofs: true,
    bytes: Buffer,
  });
  const pkg = grpc.loadPackageDefinition(def);
  const serviceDef = pkg.android.emulation.control.EmulatorController.service;

  const expectedToken = `fake-grpc-token-${process.pid}`;
  // Valid 1x1 PNG bytes
  const TINY_PNG = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    "base64",
  );

  let clipboardText = "initial-clipboard";
  let rotationEnum = "PORTRAIT"; // PORTRAIT | LANDSCAPE | REVERSE_PORTRAIT | REVERSE_LANDSCAPE
  const screenshotStreams = new Set();
  const logcatStreams = new Set();
  const events = [];

  function checkAuth(call) {
    const auth = call.metadata.get("authorization")?.[0];
    if (auth !== `Bearer ${expectedToken}`) {
      const err = new Error("missing or invalid bearer token");
      err.code = grpc.status.UNAUTHENTICATED;
      return err;
    }
    return null;
  }

  function dimsForRotation() {
    if (rotationEnum === "LANDSCAPE" || rotationEnum === "REVERSE_LANDSCAPE") {
      return { w: 640, h: 320 };
    }
    return { w: 320, h: 640 };
  }

  function makeRgbFrame() {
    const { w, h } = dimsForRotation();
    const buf = Buffer.alloc(w * h * 3, 0x42);
    return {
      format: {
        format: "RGB888",
        rotation: { rotation: rotationEnum },
        width: w,
        height: h,
      },
      width: w,
      height: h,
      image: buf,
      seq: 1,
    };
  }

  function emitLog(tag, msg) {
    const line = `12-01 10:11:12.345  1001  1002 I ${tag}: ${msg}`;
    for (const s of logcatStreams) {
      try { s.write({ contents: line }); } catch {}
    }
  }

  const server = new grpc.Server();
  let iniPath = "";
  let lockPath = "";

  function cleanup() {
    try { if (iniPath) rmSync(iniPath, { force: true }); } catch {}
    try { if (lockPath) rmSync(lockPath, { force: true }); } catch {}
  }

  server.addService(serviceDef, {
    getStatus(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      cb(null, {
        version: "36.5.10.0",
        uptime: "1500",
        booted: true,
        hardwareConfig: {
          entry: [
            { key: "hw.lcd.width", value: "320" },
            { key: "hw.lcd.height", value: "640" },
            { key: "hw.lcd.density", value: "320" },
          ],
        },
      });
    },
    getScreenshot(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      cb(null, {
        format: { format: "PNG", width: 320, height: 640, rotation: { rotation: rotationEnum } },
        width: 320,
        height: 640,
        image: TINY_PNG,
      });
    },
    streamScreenshot(call) {
      const ae = checkAuth(call);
      if (ae) { call.emit("error", ae); return; }
      screenshotStreams.add(call);
      call.write(makeRgbFrame());
      const timer = setInterval(() => {
        try { call.write(makeRgbFrame()); } catch {}
      }, 90);
      call.on("cancelled", () => { clearInterval(timer); screenshotStreams.delete(call); });
      call.on("close", () => { clearInterval(timer); screenshotStreams.delete(call); });
    },
    getClipboard(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      cb(null, { text: clipboardText });
    },
    setClipboard(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      clipboardText = String(call.request?.text ?? "");
      events.push({ type: "clipboard", text: clipboardText });
      emitLog("FakeInput", `clipboard:${clipboardText.length}`);
      cb(null, {});
    },
    sendTouch(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      const count = call.request?.touches?.length ?? 0;
      events.push({ type: "touch", count });
      emitLog("FakeInput", `touch:${count}`);
      cb(null, {});
    },
    sendKey(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      const label = call.request?.text || call.request?.key || "";
      events.push({ type: "key", label, eventType: call.request?.eventType });
      emitLog("FakeInput", `key:${label}`);
      cb(null, {});
    },
    setPhysicalModel(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      const data = call.request?.value?.data ?? [];
      const z = Number(data[2] ?? 0);
      if (z === 90) rotationEnum = "LANDSCAPE";
      else if (z === 180) rotationEnum = "REVERSE_PORTRAIT";
      else if (z === -90) rotationEnum = "REVERSE_LANDSCAPE";
      else rotationEnum = "PORTRAIT";
      events.push({ type: "rotate", rotation: rotationEnum });
      const frame = makeRgbFrame();
      for (const s of screenshotStreams) {
        try { s.write(frame); } catch {}
      }
      cb(null, {});
    },
    streamLogcat(call) {
      const ae = checkAuth(call);
      if (ae) { call.emit("error", ae); return; }
      logcatStreams.add(call);
      call.write({ contents: "12-01 10:11:12.345  1001  1002 I FakeApp: hello-from-fake-logcat" });
      call.on("cancelled", () => logcatStreams.delete(call));
      call.on("close", () => logcatStreams.delete(call));
    },
    setVmState(call, cb) {
      const ae = checkAuth(call);
      if (ae) return cb(ae);
      cb(null, {});
      if (call.request?.state === "SHUTDOWN" || call.request?.state === 5) {
        cleanup();
        setTimeout(() => {
          server.forceShutdown();
          process.exit(0);
        }, 30);
      }
    },
  });

  const port = await new Promise((resolve, reject) => {
    server.bindAsync("127.0.0.1:0", grpc.ServerCredentials.createInsecure(), (err, boundPort) => {
      if (err) reject(err);
      else resolve(boundPort);
    });
  });

  if (existsSync(avdDir)) {
    lockPath = join(avdDir, "hardware-qemu.ini.lock");
    writeFileSync(lockPath, `${process.pid}\0`);
  }
  iniPath = join(runningDir, `pid_${process.pid}.ini`);
  writeFileSync(iniPath, [
    `port.serial=5554`,
    `port.adb=5555`,
    `avd.name=${avdName}`,
    `avd.id=${avdName}`,
    `avd.dir=${avdDir}`,
    `grpc.port=${port}`,
    `grpc.token=${expectedToken}`,
    `emulator.version=36.5.10.0`,
    `cmdline=-avd ${avdName}`,
    "",
  ].join("\n"));

  process.on("SIGTERM", () => { cleanup(); server.forceShutdown(); process.exit(0); });
  process.on("SIGINT", () => { cleanup(); server.forceShutdown(); process.exit(0); });
}

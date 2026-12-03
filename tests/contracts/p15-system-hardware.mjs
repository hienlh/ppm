// Paired fixture: Linux hardware inventory (`GET /api/system/hardware`) and full-tier
// device/GPU/fan/CPU/memory/Apps metrics (`GET /api/system/resources/stream?processes=1`)
// over an identical synthetic `/sys`, `/run/udev/data`, XDG `.desktop`, and fake
// `eglinfo`/`vulkaninfo`/`nvidia-smi` environment mounted inside bwrap.
import { mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { call, check, finish, tokens, PORTS } from "/contracts/basic-lib.mjs";

const canon = (v) =>
  Array.isArray(v)
    ? v.map(canon)
    : v && typeof v === "object"
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]))
      : v;
const same = (label, a, b) =>
  check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });

const put = (path, text) => {
  mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
  writeFileSync(path, text);
};
const link = (target, linkPath) => {
  mkdirSync(linkPath.slice(0, linkPath.lastIndexOf("/")), { recursive: true });
  symlinkSync(target, linkPath);
};

// ---- synthetic /sys + /run/udev/data
// Disks: nvme0n1 (with partition + hwmon temp), sda (SATA SSD with ATA vendor dropped), sr0 (optical), loop0 (ignored), zram0 (ignored as disk, read for memory zram)
put("/sys/block/loop0/size", "100\n");
put("/sys/block/zram0/size", "100\n");
put("/sys/block/zram0/mm_stat", "10485760 2621440 3000000 0 0 0 0 0\n");

put("/sys/block/nvme0n1/size", "500118192\n");
put("/sys/block/nvme0n1/dev", "259:0\n");
put("/sys/block/nvme0n1/removable", "0\n");
put("/sys/block/nvme0n1/device/model", "TOSHIBA NVMe Fixture\n");
put("/sys/block/nvme0n1/device/serial", "SER-NVME-1\n");
put("/sys/block/nvme0n1/wwid", "eui.00080d020028e499\n");
put("/sys/block/nvme0n1/stat", "10 0 100 50 5 0 200 25 0 100 75 0 0 0 0 0 0\n");
put("/sys/block/nvme0n1/device/hwmon2/temp1_input", "38500\n");
put("/sys/block/nvme0n1/nvme0n1p1/partition", "1\n");
put("/sys/block/nvme0n1/nvme0n1p1/dev", "259:1\n");
put("/sys/block/nvme0n1/nvme0n1p1/size", "204800\n");
put("/run/udev/data/b259:1", "E:ID_FS_TYPE=vfat\n");

put("/sys/block/sda/size", "468862128\n");
put("/sys/block/sda/dev", "8:0\n");
put("/sys/block/sda/removable", "0\n");
put("/sys/block/sda/queue/rotational", "0\n");
put("/sys/block/sda/device/vendor", "ATA     \n");
put("/sys/block/sda/device/model", "CT240BX500SSD1  \n");
put("/sys/block/sda/device/wwid", "t10.ATA     CT240   ABC\n");
put("/sys/block/sda/stat", "0 0 0 0 0 0 0 0 0 0 0\n");
put("/run/udev/data/b8:0", "E:ID_SERIAL_SHORT=SATA-SER\n");

put("/sys/block/sr0/size", "2048\n");
put("/sys/block/sr0/dev", "11:0\n");
put("/sys/block/sr0/removable", "1\n");
put("/sys/block/sr0/stat", "0 0 0 0 0 0 0 0 0 0 0\n");

// NICs: lo (skipped), enp1s0 (wired), wg0 (wireguard VPN)
put("/sys/class/net/lo/type", "772\n");
put("/sys/class/net/enp1s0/type", "1\n");
put("/sys/class/net/enp1s0/ifindex", "2\n");
put("/sys/class/net/enp1s0/address", "aa:bb:cc:dd:ee:01\n");
put("/sys/class/net/enp1s0/operstate", "up\n");
put("/sys/class/net/enp1s0/speed", "2500\n");
put("/sys/class/net/enp1s0/statistics/rx_bytes", "10000\n");
put("/sys/class/net/enp1s0/statistics/tx_bytes", "20000\n");
put("/run/udev/data/n2", "E:ID_MODEL_FROM_DATABASE=RTL8125 2.5GbE\nE:ID_NET_DRIVER=r8169\n");

put("/sys/class/net/wg0/type", "65534\n");
put("/sys/class/net/wg0/ifindex", "3\n");
put("/sys/class/net/wg0/uevent", "DEVTYPE=wireguard\n");
put("/sys/class/net/wg0/operstate", "unknown\n");
put("/sys/class/net/wg0/carrier", "1\n");
put("/sys/class/net/wg0/flags", "0x10d1\n");
put("/sys/class/net/wg0/speed", "-1\n");
put("/sys/class/net/wg0/statistics/rx_bytes", "500\n");
put("/sys/class/net/wg0/statistics/tx_bytes", "700\n");

// GPUs: card0 (NVIDIA - static only in hardware, live comes from nvidia-smi), card1 (AMD), card2 (Intel i915)
mkdirSync("/sys/bus/pci/drivers/nvidia", { recursive: true });
mkdirSync("/sys/bus/pci/drivers/amdgpu", { recursive: true });
mkdirSync("/sys/bus/pci/drivers/i915", { recursive: true });

put("/sys/devices/pci0000:00/0000:01:00.0/vendor", "0x10de\n");
put("/sys/devices/pci0000:00/0000:01:00.0/current_link_speed", "16.0 GT/s PCIe\n");
put("/sys/devices/pci0000:00/0000:01:00.0/current_link_width", "16\n");
put("/sys/devices/pci0000:00/0000:01:00.0/max_link_speed", "16.0 GT/s PCIe\n");
put("/sys/devices/pci0000:00/0000:01:00.0/max_link_width", "16\n");
link("../../../bus/pci/drivers/nvidia", "/sys/devices/pci0000:00/0000:01:00.0/driver");
link("../../../devices/pci0000:00/0000:01:00.0", "/sys/class/drm/card0/device");
put("/sys/module/nvidia/version", "565.77\n");
put("/run/udev/data/+pci:0000:01:00.0", "E:ID_MODEL_FROM_DATABASE=AD102 [GeForce RTX 4090]\n");

put("/sys/devices/pci0000:00/0000:0c:00.0/vendor", "0x1002\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/current_link_speed", "8.0 GT/s PCIe\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/current_link_width", "8\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/max_link_speed", "16.0 GT/s PCIe\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/max_link_width", "16\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/gpu_busy_percent", "23\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/mem_info_vram_used", "536870912\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/mem_info_vram_total", "2147483648\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/mem_info_gtt_used", "268435456\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/mem_info_gtt_total", "34359738368\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/pp_dpm_sclk", "0: 400Mhz\n1: 1800Mhz *\n2: 2200Mhz\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/pp_dpm_mclk", "0: 1000Mhz *\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/hwmon/hwmon5/power1_average", "12500000\n");
put("/sys/devices/pci0000:00/0000:0c:00.0/hwmon/hwmon5/temp1_input", "47800\n");
link("../../../bus/pci/drivers/amdgpu", "/sys/devices/pci0000:00/0000:0c:00.0/driver");
link("../../../devices/pci0000:00/0000:0c:00.0", "/sys/class/drm/card1/device");
put("/run/udev/data/+pci:0000:0c:00.0", "E:ID_MODEL_FROM_DATABASE=Radeon 610M\n");

put("/sys/devices/pci0000:00/0000:00:02.0/vendor", "0x8086\n");
link("../../../bus/pci/drivers/i915", "/sys/devices/pci0000:00/0000:00:02.0/driver");
link("../../../devices/pci0000:00/0000:00:02.0", "/sys/class/drm/card2/device");
put("/sys/class/drm/card2/power/rc6_residency_ms", "1000\n");
put("/sys/class/drm/card2/gt_cur_freq_mhz", "950\n");
put("/sys/class/drm/card2/gt_RP0_freq_mhz", "1500\n");
put("/run/udev/data/+pci:0000:00:02.0", "E:ID_MODEL_FROM_DATABASE=UHD Graphics 770\n");

// Fans + CPU sensors + cpufreq + RAPL + DMI memory
put("/sys/class/hwmon/hwmon0/name", "nct6798\n");
put("/sys/class/hwmon/hwmon0/fan1_input", "1250\n");
put("/sys/class/hwmon/hwmon0/fan1_label", "CPU Fan\n");
put("/sys/class/hwmon/hwmon0/pwm1", "128\n");
put("/sys/class/hwmon/hwmon0/temp1_input", "41500\n");
put("/sys/class/hwmon/hwmon0/temp1_label", "SYSTIN\n");
put("/sys/class/hwmon/hwmon0/fan2_input", "0\n");
put("/sys/class/hwmon/hwmon1/name", "k10temp\n");
put("/sys/class/hwmon/hwmon1/temp1_input", "52400\n");

put("/sys/devices/system/cpu/cpu0/cpufreq/base_frequency", "3600000\n");
put("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq", "5700000\n");
put("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq", "4100000\n");
put("/sys/devices/system/cpu/cpu0/cpufreq/scaling_driver", "amd-pstate-epp\n");
put("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor", "powersave\n");
put("/sys/devices/system/cpu/cpu1/cpufreq/scaling_cur_freq", "4300000\n");

put("/sys/class/powercap/intel-rapl:0/name", "package-0\n");
put("/sys/class/powercap/intel-rapl:0/energy_uj", "100000000\n");
put("/sys/class/powercap/intel-rapl:0/intel-rapl:0:1/name", "uncore\n");
put("/sys/class/powercap/intel-rapl:0/intel-rapl:0:1/energy_uj", "10000000\n");

put("/run/udev/data/+dmi:id", [
  "E:MEMORY_ARRAY_MAX_CAPACITY=137438953472",
  "E:MEMORY_DEVICE_0_LOCATOR=DIMM_A1",
  "E:MEMORY_DEVICE_0_SIZE=34359738368",
  "E:MEMORY_DEVICE_0_TYPE=DDR5",
  "E:MEMORY_DEVICE_0_SPEED_MTS=6000",
  "E:MEMORY_DEVICE_0_MANUFACTURER=Kingston",
].join("\n") + "\n");

// Disposable fixture app process for Exec-fallback Apps matching + NVIDIA compute-apps PID
mkdirSync("/scratch/fxbin", { recursive: true });
symlinkSync("/usr/bin/sleep", "/scratch/fxbin/ppm-hw-app");
const appProc = Bun.spawn(["/scratch/fxbin/ppm-hw-app", "300"], {
  stdin: "ignore",
  stdout: "ignore",
  stderr: "ignore",
});
writeFileSync("/scratch/nv-pid", String(appProc.pid));
put("/scratch/home/.local/share/applications/ppm-hw-app.desktop", [
  "[Desktop Entry]",
  "Type=Application",
  "Name=Fixture Studio",
  "Icon=fixture-studio",
  "Exec=env WAYLAND=1 /scratch/fxbin/ppm-hw-app %U",
].join("\n") + "\n");

// ---- 1. GET /api/system/hardware paired byte-for-byte
{
  const ts = await call("ts", "/api/system/hardware");
  const rs = await call("rs", "/api/system/hardware");
  const view = (x) => ({
    s: x.status,
    b: { ...x.body, data: { ...x.body.data, ts: typeof x.body.data?.ts } },
  });
  same("GET /api/system/hardware matches TS over synthetic /sys + udev + eglinfo/vulkaninfo", view(ts), view(rs));
  check("hardware disks populated (nvme0n1, sda, sr0)", ts.body.data.disks.length === 3 && rs.body.data.disks.length === 3, rs.body.data.disks);
  check("hardware nics populated (enp1s0, wg0)", ts.body.data.nics.length === 2 && rs.body.data.nics.length === 2, rs.body.data.nics);
  check("hardware gpus populated (3 cards with API versions)", rs.body.data.gpus.length === 3 && rs.body.data.gpus[1].driverVersion === "Mesa 26.3.1-fixture" && rs.body.data.gpus[1].openglVersion === "4.6" && rs.body.data.gpus[1].vulkanVersion === "1.4.363", rs.body.data.gpus);
  check("hardware memory populated from DMI udev", rs.body.data.memory.devices.length === 1 && rs.body.data.memory.devices[0].locator === "DIMM_A1", rs.body.data.memory);
}

// ---- 2. Full-tier stream (?processes=1) over two ticks with counter advances
async function open(side) {
  const ctl = new AbortController();
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}/api/system/resources/stream?processes=1`, {
    headers: { Authorization: "Bearer " + tokens[side] },
    signal: ctl.signal,
  });
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  const frames = [];
  const next = async (timeoutMs = 10000) => {
    const end = Date.now() + timeoutMs;
    while (!frames.length) {
      const left = end - Date.now();
      if (left <= 0) throw new Error("no frame within " + timeoutMs);
      const got = await Promise.race([reader.read(), Bun.sleep(left).then(() => ({ timeout: true }))]);
      if (got.timeout) throw new Error("no frame within " + timeoutMs);
      if (got.done) return null;
      buffer += decoder.decode(got.value);
      let at;
      while ((at = buffer.indexOf("\n\n")) >= 0) {
        const raw = buffer.slice(0, at);
        buffer = buffer.slice(at + 2);
        const event = /^event: (.*)$/m.exec(raw)?.[1];
        const data = /^data: (.*)$/m.exec(raw)?.[1];
        if (event && data) frames.push({ event, data: JSON.parse(data) });
      }
    }
    return frames.shift();
  };
  return { ctl, next };
}

const streams = { ts: await open("ts"), rs: await open("rs") };
await streams.ts.next();
await streams.rs.next();
const f1 = { ts: (await streams.ts.next()).data, rs: (await streams.rs.next()).data };

// Advance synthetic counters before Tick 2
put("/sys/block/nvme0n1/stat", "30 0 1100 150 15 0 600 125 0 1100 275 0 0 0 0 0 0\n");
put("/sys/class/net/enp1s0/statistics/rx_bytes", "50000\n");
put("/sys/class/net/enp1s0/statistics/tx_bytes", "60000\n");
put("/sys/class/powercap/intel-rapl:0/energy_uj", "190000000\n");
put("/sys/class/powercap/intel-rapl:0/intel-rapl:0:1/energy_uj", "16000000\n");
put("/sys/class/drm/card2/power/rc6_residency_ms", "2000\n");

await Bun.sleep(2300);
const f2 = { ts: (await streams.ts.next()).data, rs: (await streams.rs.next()).data };

for (const [label, frame] of [["tick1", f1], ["tick2", f2]]) {
  same(`${label}: system.fans match byte-for-byte`, frame.ts.system.fans, frame.rs.system.fans);
  same(`${label}: system.cpu static/sensor fields match`, {
    currentMHz: frame.ts.system.cpu.currentMHz,
    tempC: frame.ts.system.cpu.tempC,
    hasPowerW: label === "tick2" ? typeof frame.ts.system.cpu.powerW : "baseline",
    hasKernel: typeof frame.ts.system.cpu.kernelPercent,
    coreKernelLen: frame.ts.system.cpu.coreKernel?.length,
    hasThreads: typeof frame.ts.system.cpu.threadCount,
    hasHandles: typeof frame.ts.system.cpu.handleCount,
  }, {
    currentMHz: frame.rs.system.cpu.currentMHz,
    tempC: frame.rs.system.cpu.tempC,
    hasPowerW: label === "tick2" ? typeof frame.rs.system.cpu.powerW : "baseline",
    hasKernel: typeof frame.rs.system.cpu.kernelPercent,
    coreKernelLen: frame.rs.system.cpu.coreKernel?.length,
    hasThreads: typeof frame.rs.system.cpu.threadCount,
    hasHandles: typeof frame.rs.system.cpu.handleCount,
  });
  same(`${label}: system.mem zram fields match`, {
    c: frame.ts.system.mem.zramCompressedMB,
    s: frame.ts.system.mem.zramSavingsMB,
    hasInUse: typeof frame.ts.system.mem.inUseBytes,
    hasMod: typeof frame.ts.system.mem.modifiedBytes,
    hasStandby: typeof frame.ts.system.mem.standbyBytes,
    hasFree: typeof frame.ts.system.mem.freeBytes,
    hasCached: typeof frame.ts.system.mem.cachedMB,
  }, {
    c: frame.rs.system.mem.zramCompressedMB,
    s: frame.rs.system.mem.zramSavingsMB,
    hasInUse: typeof frame.rs.system.mem.inUseBytes,
    hasMod: typeof frame.rs.system.mem.modifiedBytes,
    hasStandby: typeof frame.rs.system.mem.standbyBytes,
    hasFree: typeof frame.rs.system.mem.freeBytes,
    hasCached: typeof frame.rs.system.mem.cachedMB,
  });
  // NVIDIA + AMD + Intel GPU list (NVIDIA DRM card0 skipped, so 3 total: RTX 4090, Radeon 610M, UHD 770)
  const gpuShape = (gpus) => gpus.map((g) => ({
    ...g,
    // rc6/uncore depend on exact dt between ticks (and tick1 has no baseline on rs)
    utilPercent: g.id === "0000:00:02.0" ? typeof g.utilPercent : g.utilPercent,
    powerW: g.id === "0000:00:02.0" ? (label === "tick2" ? typeof g.powerW : "baseline") : g.powerW,
  }));
  same(`${label}: system.gpus (NVIDIA + AMD + Intel) match`, gpuShape(frame.ts.system.gpus), gpuShape(frame.rs.system.gpus));
  same(`${label}: apps list matches`, frame.ts.apps, frame.rs.apps);

  const tsRow = frame.ts.processes.find((p) => p.pid === appProc.pid);
  const rsRow = frame.rs.processes.find((p) => p.pid === appProc.pid);
  same(`${label}: per-process NVIDIA VRAM merged`, tsRow?.gpuMemMB, rsRow?.gpuMemMB);
}

// Verify tick2 measured positive rates on both servers (and disk/nic shape)
check("tick2 (rs): nvme0n1 measured positive rates + responseMs + tempC",
  f2.rs.system.disks[0].id === "nvme0n1" &&
  f2.rs.system.disks[0].available === true &&
  f2.rs.system.disks[0].readBps > 0 &&
  f2.rs.system.disks[0].writeBps > 0 &&
  f2.rs.system.disks[0].responseMs === 6.67 &&
  f2.rs.system.disks[0].tempC === 38.5,
  f2.rs.system.disks[0]);
check("tick2 (rs): enp1s0 measured positive rx/tx rates and linkMbps",
  f2.rs.system.nics[0].id === "enp1s0" &&
  f2.rs.system.nics[0].available === true &&
  f2.rs.system.nics[0].rxBps > 0 &&
  f2.rs.system.nics[0].txBps > 0 &&
  f2.rs.system.nics[0].linkMbps === 2500 &&
  f2.rs.system.nics[0].state === "connected",
  f2.rs.system.nics[0]);
check("tick2 (rs): Fixture Studio matched in apps",
  f2.rs.apps.some((a) => a.id === "ppm-hw-app" && a.name === "Fixture Studio" && a.icon === "fixture-studio" && a.pids.includes(appProc.pid)),
  f2.rs.apps);
check("tick2 (rs): CPU RAPL powerW positive and Intel i915 uncore powerW positive",
  f2.rs.system.cpu.powerW > 0 && f2.rs.system.gpus[2].powerW > 0,
  { cpuPowerW: f2.rs.system.cpu.powerW, igpuPowerW: f2.rs.system.gpus[2].powerW });

for (const side of ["ts", "rs"]) streams[side].ctl.abort();
appProc.kill();
finish("p15-system-hardware");

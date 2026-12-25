import { describe, expect, test } from "bun:test";
import { ppmToolHasOwnLine, ppmToolSummary } from "@/lib/ppm-tool-call";

// The answer machines_status gives (ppm-server assistant/live_state.rs status_json), trimmed to what the card reads.
const answer = {
  host: "HIEN-PC",
  memory: { measuredAt: "2026-12-19T20:39:30Z", freeCommitMB: 11059, freeRamMB: 9728, hint: "the warn floor is 6 GB, so the machine is NOT short of memory" },
  disks: { measuredAt: "2026-12-19T20:39:30Z", drives: [{ name: "C:", low: false }, { name: "D:", low: true }] },
  watchedMachines: { measuredAt: "2026-12-19T20:40:00Z", machines: [{ name: "hienlh-mbp", state: "online" }] },
};

describe("machines_status card", () => {
  test("has a line of its own, under Claude's and Codex's names", () => {
    expect(ppmToolHasOwnLine("machines_status")).toBe(true);
    for (const name of ["mcp__ppm-assistant__machines_status", "ppm_assistant:machines_status"]) {
      const s = ppmToolSummary(name, {}, { output: JSON.stringify(answer), isError: false });
      expect(s).toEqual({ label: "Machine status", detail: "HIEN-PC not short, 10.8 GB free commit · D: low · hienlh-mbp online" });
    }
  });

  test("running, failed and unreadable answers show the plain name, never undefined", () => {
    expect(ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { isError: false })).toEqual({ label: "Machine status" });
    expect(ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { output: "boom", isError: true })).toEqual({ label: "Machine status" });
    expect(ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { output: "not json", isError: false })).toEqual({ label: "Machine status" });
  });

  test("readers that failed and a low machine read as such", () => {
    const odd = {
      host: "HIEN-PC",
      memory: { error: "the commit counter could not be read" },
      disks: { drives: [] },
      watchedMachines: { error: "tailscale is not installed" },
    };
    const s = ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { output: JSON.stringify(odd), isError: false });
    expect(s?.detail).toBe("HIEN-PC · memory unknown · machines unknown");
    const low = { ...answer, memory: { freeCommitMB: 2048, judged: "free commit", hint: "under the block floor of 3 GB: the machine IS short of memory, and heavy jobs are held" }, watchedMachines: { note: "No machine is watched" } };
    expect(ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { output: JSON.stringify(low), isError: false })?.detail).toBe("HIEN-PC short, 2.0 GB free commit · D: low");
  });

  test("the warn band reads as not short, and the verdict comes before the figures", () => {
    const band = { ...answer, memory: { freeCommitMB: 13414, judged: "free commit", hint: "below the warn floor of 15 GB, above the block floor of 10 GB: heavy jobs still run, so the machine is NOT short of memory" } };
    expect(ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { output: JSON.stringify(band), isError: false })?.detail).toBe("HIEN-PC not short, 13.1 GB free commit · D: low · hienlh-mbp online");
    const linux = { host: "box", memory: { freeCommitMB: 4096, judged: "free memory (RAM + swap)", hint: "the warn floor is 2 GB, so the machine is NOT short of memory" } };
    expect(ppmToolSummary("mcp__ppm-assistant__machines_status", {}, { output: JSON.stringify(linux), isError: false })?.detail).toBe("box not short, 4.0 GB free memory (RAM + swap)");
  });
});

import { describe, expect, it } from "bun:test";
import {
  detectInstallMethod,
  npmInPrefix,
  npmPrefixOf,
  pathWithInstallerDir,
  type InstallLocation,
} from "../../../src/services/upgrade-install-location.ts";

const BUN = "/home/u/.bun/bin/bun";
const BUN_GLOBAL = "/home/u/.bun/install/global/node_modules/@hienlh/ppm";

const at = (packageRoot: string, over: Partial<InstallLocation> = {}): InstallLocation => ({
  packageRoot,
  bunGlobalRoot: BUN_GLOBAL,
  execPath: BUN,
  compiled: false,
  platform: "linux",
  ...over,
});

describe("detectInstallMethod", () => {
  it("calls a copy in bun's global folder a bun install", () => {
    expect(detectInstallMethod(at(BUN_GLOBAL))).toBe("bun");
  });

  it("calls an npm -g copy an npm install although bun runs it (the #!/usr/bin/env bun shebang)", () => {
    expect(detectInstallMethod(at("/usr/local/lib/node_modules/@hienlh/ppm"))).toBe("npm");
    expect(detectInstallMethod(at("/home/u/.nvm/versions/node/v22.11.0/lib/node_modules/@hienlh/ppm"))).toBe("npm");
  });

  it("reads Windows paths with either case and separator", () => {
    const win = { platform: "win32" as const, execPath: "C:\\Users\\u\\.bun\\bin\\bun.exe", bunGlobalRoot: "C:\\Users\\u\\.bun\\install\\global\\node_modules\\@hienlh\\ppm" };
    expect(detectInstallMethod(at("c:/users/u/.bun/install/global/node_modules/@hienlh/ppm", win))).toBe("bun");
    expect(detectInstallMethod(at("C:\\Users\\u\\AppData\\Roaming\\npm\\node_modules\\@hienlh\\ppm", win))).toBe("npm");
  });

  it("keeps the runtime rule for a source checkout", () => {
    expect(detectInstallMethod(at("/home/u/ppm"))).toBe("bun");
    expect(detectInstallMethod(at("/home/u/ppm", { execPath: "/usr/bin/node" }))).toBe("npm");
  });

  it("calls a compiled binary a binary wherever it sits", () => {
    expect(detectInstallMethod(at(BUN_GLOBAL, { compiled: true }))).toBe("binary");
  });
});

describe("npmPrefixOf", () => {
  const all = () => true;

  it("strips lib/node_modules/@hienlh/ppm on Linux and macOS", () => {
    expect(npmPrefixOf("/usr/local/lib/node_modules/@hienlh/ppm", "linux", all)).toBe("/usr/local");
    expect(npmPrefixOf("/opt/homebrew/lib/node_modules/@hienlh/ppm/", "darwin", all)).toBe("/opt/homebrew");
  });

  it("strips node_modules/@hienlh/ppm on Windows, spaces and all", () => {
    expect(npmPrefixOf("C:\\Users\\Games Room\\AppData\\Roaming\\npm\\node_modules\\@hienlh\\ppm", "win32", all))
      .toBe("C:\\Users\\Games Room\\AppData\\Roaming\\npm");
  });

  it("needs the ppm launcher npm -g writes, at the place npm writes it", () => {
    const seen: string[] = [];
    const only = (want: string) => (p: string) => { seen.push(p); return p === want; };
    expect(npmPrefixOf("/usr/local/lib/node_modules/@hienlh/ppm", "linux", only("/usr/local/bin/ppm"))).toBe("/usr/local");
    expect(npmPrefixOf("C:\\npm\\node_modules\\@hienlh\\ppm", "win32", only("C:\\npm\\ppm.cmd"))).toBe("C:\\npm");
    expect(seen).toEqual(["/usr/local/bin/ppm", "C:\\npm\\ppm.cmd"]);
  });

  it("answers null for a layout npm -g does not make", () => {
    expect(npmPrefixOf("/home/u/ppm", "linux", all)).toBeNull();
    expect(npmPrefixOf("/srv/app/node_modules/@hienlh/ppm", "linux", all)).toBeNull(); // a project dependency
    // Same shape as npm's on Windows, but no ppm.cmd beside it: a project, a yarn or pnpm folder.
    expect(npmPrefixOf("C:\\proj\\node_modules\\@hienlh\\ppm", "win32", () => false)).toBeNull();
  });
});

describe("npmInPrefix", () => {
  it("finds the prefix's own npm and nothing else", () => {
    const seen: string[] = [];
    const exists = (p: string) => { seen.push(p); return true; };
    expect(npmInPrefix("/usr/local", "linux", exists)).toBe("/usr/local/bin/npm");
    expect(npmInPrefix("C:\\npm", "win32", exists)).toBe("C:\\npm\\npm.cmd");
    expect(npmInPrefix("/usr/local", "linux", () => false)).toBeNull();
  });
});

describe("pathWithInstallerDir", () => {
  it("puts the installer's folder first, so `#!/usr/bin/env node` finds the node beside npm", () => {
    expect(pathWithInstallerDir("/n/bin/npm", "/usr/bin", ":")).toBe("/n/bin:/usr/bin");
    expect(pathWithInstallerDir("/n/bin/npm", undefined, ":")).toBe("/n/bin");
    expect(pathWithInstallerDir("npm", "/usr/bin", ":")).toBe("/usr/bin");
  });
});

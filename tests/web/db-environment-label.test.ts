/** The environment word an SQL approval shows, read from a connection's folder and name. */
import { describe, expect, it } from "bun:test";
import { dbEnvironment } from "../../src/shared/db-environment-label";

describe("dbEnvironment", () => {
  it("reads the folder", () => {
    expect(dbEnvironment("Prod", "payroll")).toBe("prod");
    expect(dbEnvironment("Staging", "payroll")).toBe("staging");
    expect(dbEnvironment("Demo", "payroll")).toBe("demo");
    expect(dbEnvironment("Develop", "payroll")).toBe("dev");
  });

  it("reads the connection name when the folder says nothing", () => {
    expect(dbEnvironment(null, "prod_umbrella")).toBe("prod");
    expect(dbEnvironment("", "staging_payroll")).toBe("staging");
    expect(dbEnvironment(undefined, "demo_umbrella")).toBe("demo");
    expect(dbEnvironment("Nxsys", "dev_payroll")).toBe("dev");
    expect(dbEnvironment(null, "Production replica")).toBe("prod");
    expect(dbEnvironment(null, "preprod")).toBe("staging");
  });

  it("lets the more dangerous environment win when folder and name disagree", () => {
    expect(dbEnvironment("Demo", "prod_payroll")).toBe("prod");
    expect(dbEnvironment("Develop", "staging_payroll")).toBe("staging");
    expect(dbEnvironment("Prod", "dev_copy")).toBe("prod");
  });

  it("does not mistake words that only contain an environment for one", () => {
    expect(dbEnvironment(null, "product catalog")).toBeNull();
    expect(dbEnvironment(null, "demographics")).toBeNull();
    expect(dbEnvironment("Live data", "x")).toBe("prod");
    expect(dbEnvironment("Test", "prd_main")).toBe("prod");
    expect(dbEnvironment(null, "device log")).toBeNull();
    expect(dbEnvironment(null, "main")).toBeNull();
    expect(dbEnvironment(null, null)).toBeNull();
  });
});

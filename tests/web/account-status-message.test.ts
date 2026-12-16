import { expect, test } from "bun:test";
import { accountStatusMessage } from "../../src/shared/account-status-message";

test("account status clears when selection completes or CLI streams", () => {
  expect(accountStatusMessage({type:"status_update",phase:"routing",message:"Checking account availability..."})).toBe("Checking account availability...");
  expect(accountStatusMessage({type:"status_update",phase:"ready",message:""})).toBeNull();
  for (const type of ["thinking", "text", "tool_use"]) {
    expect(accountStatusMessage({type})).toBeNull();
    expect(accountStatusMessage({type,parentToolUseId:"child"})).toBeUndefined();
  }
});

test("account wait status preserves the reason and reset time", () => {
  expect(accountStatusMessage({type:"status_update",phase:"waiting",message:"Waiting for an account: all held until 14:00"})).toBe("Waiting for an account: all held until 14:00");
});

test("cap-switch notice remains until the first top-level CLI output", () => {
  let status: string | null = null;
  const apply = (event: Parameters<typeof accountStatusMessage>[0]) => {
    const next = accountStatusMessage(event);
    if (next !== undefined) status = next;
  };
  apply({type:"status_update",phase:"ready",message:""});
  apply({type:"status_update",phase:"switching",message:"Alex reached its 95% cap; switched to Jim"});
  apply({type:"phase_changed",phase:"initializing"});
  expect(status).toBe("Alex reached its 95% cap; switched to Jim");
  apply({type:"thinking",parentToolUseId:"child"});
  expect(status).toBe("Alex reached its 95% cap; switched to Jim");
  apply({type:"thinking"});
  expect(status).toBeNull();
});

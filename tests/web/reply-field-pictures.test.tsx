import { afterAll, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act, createRef } = await import("react");
const { DecisionReplyField } = await import("../../src/web/components/assistant/cards/decision-set/decision-reply-field");
afterAll(uninstallDom);

async function field(text = "a mở ra thấy offline") {
  const changes: Array<{ text: string; images: unknown[] }> = [];
  let sent = 0;
  const ref = createRef<HTMLTextAreaElement>();
  const view = await mount(<DecisionReplyField value={{ text, images: [] }} onChange={c => changes.push(c)} tone="decision" focused={false} onFocus={() => {}} inputRef={ref}
    onKeyDown={() => {}} placeholder="Your words…" onSend={() => { sent += 1; }} sendDisabled={false} />);
  const input = view.container.querySelector<HTMLInputElement>("input[type=file]")!;
  const attach = async (file: File) => {
    Object.defineProperty(input, "files", { configurable: true, value: [file] });
    await act(async () => { input.dispatchEvent(new Event("change", { bubbles: true })); await new Promise(r => setTimeout(r, 30)); });
  };
  const message = () => view.container.querySelector("[role=alert]")?.textContent ?? null;
  return { view, input, attach, message, changes, sent: () => sent };
}

test("the file picker offers TIFF as well as the usual pictures, and leaves HEIC out so iOS Safari hands over a JPEG", async () => {
  const f = await field();
  try {
    const accept = f.input.getAttribute("accept") ?? "";
    for (const t of ["image/png", "image/jpeg", "image/tiff", ".tiff"]) expect(accept).toContain(t);
    expect(accept.toLowerCase()).not.toContain("heic");
    expect(accept.toLowerCase()).not.toContain("heif");
  } finally { await f.view.unmount(); }
});

test("a HEIC photo is named and told to be converted to JPEG, adds no picture, and the text reply still goes", async () => {
  const f = await field("a mở ra thấy offline");
  try {
    await f.attach(new File([new Uint8Array([0, 0, 0, 24, 0x66, 0x74, 0x79, 0x70])], "IMG_0042.HEIC", { type: "image/heic" }));
    expect(f.message()).toBe("IMG_0042.HEIC is a HEIC photo. Convert it to JPEG first.");
    expect(f.changes.length).toBe(0);
    const send = f.view.container.querySelector<HTMLButtonElement>("[data-decision-send]")!;
    expect(send.disabled).toBe(false);
    await act(async () => { send.click(); });
    expect(f.sent()).toBe(1);
  } finally { await f.view.unmount(); }
});

test("a TIFF that cannot be converted says so clearly, adds no picture, and leaves the words and the send button alone", async () => {
  const f = await field("a mở ra thấy offline");
  try {
    await f.attach(new File([new Uint8Array([0x4d, 0x4d, 0x00, 0x2a, 1, 2, 3, 4])], "file-af42ccf6b127.tiff", { type: "image/tiff" }));
    expect(f.message()).toBe("file-af42ccf6b127.tiff could not be converted. Try a PNG or JPEG.");
    expect(f.changes.length).toBe(0); // nothing was added, nothing was cleared
    expect((f.view.container.querySelector("[data-decision-reply]") as HTMLTextAreaElement).value).toBe("a mở ra thấy offline");
    const send = f.view.container.querySelector<HTMLButtonElement>("[data-decision-send]")!;
    expect(send.disabled).toBe(false);
    await act(async () => { send.click(); });
    expect(f.sent()).toBe(1); // the text reply still goes
  } finally { await f.view.unmount(); }
});

test("a good TIFF is converted before anything else looks at it (it reaches the resize step as a PNG with the new name)", async () => {
  const f = await field();
  try {
    const tiff = readFileSync(join(import.meta.dir, "..", "fixtures", "images", "mac-screenshot-paste.tiff"));
    await f.attach(new File([tiff], "file-af42ccf6b127.tiff", { type: "image/tiff" }));
    // This DOM has no canvas or image decoder, so the resize step cannot measure the PNG; what it says names the converted file.
    // (The real browser run is the e2e.) It must not be the conversion's own message.
    expect(f.message()).toBe("file-af42ccf6b127.png could not be read. Try a PNG or JPEG.");
  } finally { await f.view.unmount(); }
});

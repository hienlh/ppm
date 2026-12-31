import { afterAll, expect, test } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const React = await import("react");
const { PpmToolLinks } = await import("../../src/web/components/chat/ppm-tool-header");
afterAll(uninstallDom);

test("the spec button is drawn and says which spec it opens", async () => {
  const view = await mount(<PpmToolLinks summary={{ label: "Added work note", spec: { slug: "login-page" } }} projectName="p" />);
  try {
    const button = view.container.querySelector('[data-ppm-tool-spec="login-page"]');
    expect(button?.getAttribute("title")).toBe("Open spec login-page");
  } finally { await view.unmount(); }
});

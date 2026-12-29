/** A tab, window or view that is hidden and shown again keeps the reader's place. */
import { useLayoutEffect } from "react";
import { CsvPreview } from "../../src/web/components/editor/csv-preview";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom.tsx";
import { holdsPlace, parkElement, parkProject, windowHoldsPlace } from "../../src/web/components/layout/park-element";
import { previewScroll } from "../../src/web/lib/preview-scroll";
import { firstReveal, forgetTab, getView, keepTab, setView } from "../../src/web/lib/tab-view-memory";
import { useKeptScroll } from "../../src/web/hooks/use-kept-scroll";

beforeAll(() => {
  installDom();
  installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
});
afterAll(() => uninstallDom());

function el(html: string): HTMLElement {
  const div = document.createElement("div");
  div.innerHTML = html;
  return div;
}

describe("parking a hidden tab", () => {
  test("a tab holding an HTML preview stays laid out, unseen and unreachable", () => {
    const tab = el("<iframe data-keep-place></iframe>");
    parkElement(tab, true, holdsPlace(tab));
    expect(tab.style.display).toBe("");
    expect(tab.style.visibility).toBe("hidden");
    expect(tab.style.opacity).toBe("0");
    expect(tab.inert).toBe(true);
    parkElement(tab, false, holdsPlace(tab));
    expect(tab.style.visibility).toBe("");
    expect(tab.style.opacity).toBe("");
    expect(tab.inert).toBe(false);
  });

  test("every other tab keeps display: none", () => {
    const tab = el("<iframe></iframe>");
    parkElement(tab, true, holdsPlace(tab));
    expect(tab.style.display).toBe("none");
    expect(tab.inert).toBe(false);
  });

  test("a hidden project showing an HTML preview stays laid out, out of the flow", () => {
    const project = el('<div data-tab-pool-id="a"><iframe data-keep-place></iframe></div>');
    parkProject(project, true);
    expect(project.style.display).toBe("");
    expect(project.style.visibility).toBe("hidden");
    expect(project.style.position).toBe("absolute");
    expect(project.inert).toBe(true);
    parkProject(project, false);
    expect(project.style.position).toBe("");
    expect(project.style.visibility).toBe("");
    const plain = el('<div data-tab-pool-id="b"></div>');
    parkProject(plain, true);
    expect(plain.style.display).toBe("none");
    expect(plain.style.position).toBe("");
  });

  test("a hidden project with a second tab on screen goes out of layout altogether", () => {
    const project = el('<div data-tab-pool-id="a"><iframe data-keep-place></iframe></div><div data-tab-pool-id="chat"></div>');
    parkProject(project, true);
    expect(project.style.display).toBe("none");
  });

  test("a window counts only the tab in front", () => {
    const hiddenHtml = '<div data-tab-pool-id="a" data-parked><iframe data-keep-place></iframe></div>';
    expect(windowHoldsPlace(el(`<div data-tab-pool-id="chat"></div>${hiddenHtml}`))).toBe(false);
    expect(windowHoldsPlace(el('<div data-tab-pool-id="a"><iframe data-keep-place></iframe></div>'))).toBe(true);
  });
});

describe("HTML preview position across reloads", () => {
  test("a frame with no size does not overwrite it", () => {
    const scroll = previewScroll("t1", "a.html");
    scroll.record({ x: 0, y: 2000 }, true, 0);
    scroll.record({ x: 0, y: 0 }, false, 10);
    expect(scroll.restore(20)).toEqual({ x: 0, y: 2000 });
  });

  test("the clamped echo of a restore does not lower it", () => {
    const scroll = previewScroll("t2", "a.html");
    scroll.record({ x: 0, y: 2000 }, true, 0);
    scroll.restore(1000);
    scroll.record({ x: 0, y: 600 }, true, 1100);
    expect(scroll.restore(3000)).toEqual({ x: 0, y: 2000 });
  });

  test("it is sent again on load unless the reader has scrolled since", () => {
    const scroll = previewScroll("t3", "a.html");
    scroll.record({ x: 0, y: 2000 }, true, 0);
    scroll.restore(1000);
    expect(scroll.again(1100)).toEqual({ x: 0, y: 2000 });
    scroll.record({ x: 0, y: 2500 }, true, 3000);
    expect(scroll.again(3100)).toBeNull();
  });

  test("it belongs to one tab and goes with it", () => {
    previewScroll("t4", "a.html").record({ x: 0, y: 70 }, true, 0);
    expect(previewScroll("t5", "a.html").restore()).toBeNull();
    forgetTab("t4");
    expect(previewScroll("t4", "a.html").restore()).toBeNull();
  });
});

describe("what a tab kept goes with it", () => {
  test("a write that arrives after the close is dropped, and a reopened tab keeps again", () => {
    keepTab("closed");
    forgetTab("closed");
    setView("closed", "k", 1);
    expect(getView("closed", "k")).toBeUndefined();
    keepTab("closed");
    setView("closed", "k", 2);
    expect(getView("closed", "k")).toBe(2);
    forgetTab("closed");
  });

  test("the CSV row heights: kept across Table/Raw, not after the tab is closed", async () => {
    function Tab({ table }: { table: boolean }) {
      useLayoutEffect(() => {
        keepTab("csv");
        return () => forgetTab("csv");
      }, []);
      return table ? <CsvPreview content={"a,b\n1,2"} onContentChange={() => {}} view={{ tabId: "csv", key: "rows" }} /> : null;
    }
    const view = await mount(<Tab table />);
    await view.rerender(<Tab table={false} />);
    expect(getView("csv", "rows")).toBeDefined();
    await view.rerender(<Tab table />);
    await view.unmount();
    expect(getView("csv", "rows")).toBeUndefined();
  });
});

test("a line jump wins once per target", () => {
  expect(firstReveal("r", "a.md", "12")).toBe(true);
  expect(firstReveal("r", "a.md", "12")).toBe(false);
  expect(firstReveal("r", "a.md", "40")).toBe(true);
});

describe("a view that unmounts and comes back", () => {
  function View() {
    const ref = useKeptScroll("v", "md", ".main");
    return (
      <div ref={ref}>
        <div className="main"><pre>code</pre></div>
      </div>
    );
  }

  /** happy-dom lays nothing out, so the scroller's size is given to it. */
  function sized(node: Element): HTMLElement {
    Object.defineProperty(node, "clientHeight", { value: 100, configurable: true });
    Object.defineProperty(node, "scrollHeight", { value: 5000, configurable: true });
    return node as HTMLElement;
  }

  test("remembers its main scroller and ignores the ones inside", async () => {
    const first = await mount(<View />);
    const main = sized(first.container.querySelector(".main")!);
    main.scrollTop = 900;
    main.dispatchEvent(new Event("scroll"));
    const pre = sized(first.container.querySelector("pre")!);
    pre.scrollTop = 5;
    pre.dispatchEvent(new Event("scroll"));
    await first.unmount();
    expect(getView<{ top: number }>("v", "md")?.top).toBe(900);

    const second = await mount(<View />);
    const again = sized(second.container.querySelector(".main")!);
    // Content arriving is what triggers the restore.
    again.appendChild(document.createElement("img"));
    await new Promise((r) => setTimeout(r, 10));
    expect(again.scrollTop).toBe(900);
    await second.unmount();
  });
});

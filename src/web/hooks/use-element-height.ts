/**
 * An element's rendered height, kept current with a `ResizeObserver`. A callback ref rather than an
 * object ref so it also follows an element that mounts or unmounts later (a strip that appears only
 * once there is something to put in it).
 */
import { useCallback, useEffect, useRef, useState } from "react";

export function useElementHeight<T extends HTMLElement>(): [(el: T | null) => void, number] {
  const [height, setHeight] = useState(0);
  const observer = useRef<ResizeObserver | null>(null);
  const ref = useCallback((el: T | null) => {
    observer.current?.disconnect();
    observer.current = null;
    if (!el) {
      setHeight(0);
      return;
    }
    setHeight(el.getBoundingClientRect().height);
    if (typeof ResizeObserver === "undefined") return;
    observer.current = new ResizeObserver(() => setHeight(el.getBoundingClientRect().height));
    observer.current.observe(el);
  }, []);
  useEffect(() => () => observer.current?.disconnect(), []);
  return [ref, height];
}

/** Clear the browser's and the service worker's caches, then reload, so the page comes back on
 *  the bundle the server serves now rather than one a cache kept. */
export async function clearCachesAndReload(): Promise<void> {
  if ("caches" in window) {
    const keys = await caches.keys();
    await Promise.all(keys.map((k) => caches.delete(k)));
  }
  window.location.reload();
}

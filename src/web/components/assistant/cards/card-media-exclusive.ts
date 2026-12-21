/**
 * One clip plays at a time across every card on the page: starting one pauses the one that was
 * playing, so two attachments never talk over each other and the user can switch between them to
 * compare. Audio players and inline videos both call `claimPlayback` from their `play` event.
 */
let current: HTMLMediaElement | null = null;

export function claimPlayback(el: HTMLMediaElement): void {
  if (current && current !== el && !current.paused) current.pause();
  current = el;
}

/** Forget `el` when it is unmounted, so the module never holds a detached element. */
export function releasePlayback(el: HTMLMediaElement): void {
  if (current === el) current = null;
}

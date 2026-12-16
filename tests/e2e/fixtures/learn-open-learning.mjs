// Opens the Learning window from the rail, on either rail: the classic one (a footer button,
// `[data-rail-util="learning"]`) or the pinned rail of ppm/164, where Learning is an item of its own when pinned
// (`[data-rail-item="w:learning"]`) and otherwise sits in "⋯ More" (`[data-more-item="w:learning"]`).
export const RAIL_READY = '[data-rail-util]:visible, [data-rail-item]:visible';
// Learning where it is pinned, or the "⋯ More" button that is drawn after the pinned items: whichever shows first
// says the rail is complete. Waiting only for RAIL_READY let the first pinned item satisfy it, and a Learning item
// drawn a moment later was missed, so the helper went through More for a Learning that was pinned.
const LEARNING_DIRECT = '[data-rail-util="learning"]:visible, [data-rail-item="w:learning"]:visible';
const RAIL_COMPLETE = `${LEARNING_DIRECT}, [data-rail-item="more"]:visible`;

export async function openLearningFromRail(pg) {
  await pg.locator(RAIL_READY).first().waitFor({ timeout: 30000 });
  await pg.locator(RAIL_COMPLETE).first().waitFor({ timeout: 30000 });
  const direct = pg.locator(LEARNING_DIRECT);
  if (await direct.count()) return direct.first().click();
  await pg.locator('[data-rail-item="more"]:visible').click();
  await pg.locator('[data-more-item="w:learning"]').click();
}

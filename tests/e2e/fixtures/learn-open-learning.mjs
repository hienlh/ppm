// Opens the Learning window from the rail, on either rail: the classic one (a footer button,
// `[data-rail-util="learning"]`) or the pinned rail of ppm/164, where Learning is an item of its own when pinned
// (`[data-rail-item="w:learning"]`) and otherwise sits in "⋯ More" (`[data-more-item="w:learning"]`).
export const RAIL_READY = '[data-rail-util]:visible, [data-rail-item]:visible';

export async function openLearningFromRail(pg) {
  await pg.locator(RAIL_READY).first().waitFor({ timeout: 30000 });
  const direct = pg.locator('[data-rail-util="learning"]:visible, [data-rail-item="w:learning"]:visible');
  if (await direct.count()) return direct.first().click();
  await pg.locator('[data-rail-item="more"]:visible').click();
  await pg.locator('[data-more-item="w:learning"]').click();
}

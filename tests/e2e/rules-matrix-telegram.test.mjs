import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtempSync } from 'node:fs';
import { prepareTelegram, telegram } from './fixtures/rules-matrix-telegram.mjs';

// Force delivery during stop, rather than hoping the real outbound race happens.
// Exercise the actual matrix helper with a deterministic fake transport/lifecycle.
for (const action of ['approve', 'revert']) {
  for (const reject of [false, true]) test(`${action}: old generation excluded; callback ${reject ? 'rejection fails immediately' : 'correlated'}`, async t => {
    const requests = [];
    let running = false, status = 'open', heldAfterStop = false, pressed;
    let cardId = 'previous-card';
    const title = 'Assistant proposed rules';
    const card = (code, id = cardId) => ({ method: 'sendMessage', message_id: code === 'old' ? 500 : 600,
      body: { text: `${title} /waiting?card=${id}`, reply_markup: { inline_keyboard: [[
        { text: 'Approve', callback_data: `${code}-approve` }, { text: 'Revert', callback_data: `${code}-revert` },
      ]] } } });
    t.mock.method(globalThis, 'fetch', async (url, options) => {
      if (url.endsWith('/__requests')) return Response.json(requests);
      const body = JSON.parse(options.body);
      if (url.endsWith('/__push')) {
        if (body.text.startsWith('/start')) requests.push({ method: 'sendMessage', body: { text: 'Connected' } });
        else {
          // An old in-flight HTTP send can arrive AFTER the stop boundary.
          requests.push(card('old-late', 'previous-card'));
          requests.push(card('unrelated', 'another-card'));
          requests.push(card('live'));
        }
      } else if (url.endsWith('/__push_callback')) {
        pressed = body.data;
        assert.equal(heldAfterStop, true);
        assert.equal(pressed, `live-${action}`, 'must not select pre-stop or same-title unrelated buttons');
        // A different callback's failure must not contaminate this result.
        requests.push({ method: 'answerCallbackQuery', body: { callback_query_id: 'unrelated', show_alert: true, text: 'Other callback failed' } });
        requests.push({ method: 'answerCallbackQuery', body: { callback_query_id: body.id,
          text: reject ? 'This button is no longer valid.' : action === 'approve' ? 'Change approved.' : 'Change reverted.' } });
        if (!reject) {
          status = 'answered';
          requests.push({ method: 'editMessageReplyMarkup', body: { message_id: 600 } });
        }
      }
      return Response.json({ ok: true });
    });
    const rig = {
      out: mkdtempSync('D:/ppm-wt/ppm325-telegram-unit-'), tgApi: 'http://fixture',
      db: { prepare: () => ({ run: () => { assert.equal(running, false); heldAfterStop = true; } }), exec: () => {} },
      call: async (method, path, body) => {
        if (path.endsWith('/connect')) return { url: 'https://fixture/?start=pair' };
        if (method === 'GET') return { running };
        if (path.endsWith('/clawbot')) {
          if (body.enabled === false) requests.push(card('old'));
          running = body.enabled;
        }
        return {};
      },
    };
    const decide = await telegram(rig);
    await prepareTelegram(rig);
    assert.equal(running, false, 'proposal is created with the old bridge disabled');
    cardId = 'current-card';
    const result = decide({ cardId, cardTitle: title, kind: 'assistant-global', provider: 'claude', status: () => status }, action);
    if (reject) await assert.rejects(result, /Telegram callback result/);
    else await result;
    assert.equal(pressed, `live-${action}`);
  });
}

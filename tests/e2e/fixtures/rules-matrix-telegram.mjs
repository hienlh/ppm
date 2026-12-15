import assert from 'node:assert/strict';
import { until } from './rules-matrix-runtime.mjs';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';

// Call before seeding: stopping does not drain already-running outbound HTTP sends.
// A proposal created while disabled cannot acquire an old generation's button codes.
export async function prepareTelegram(rig) {
  await rig.call('PUT', '/api/settings/clawbot', { enabled: false });
  await until('fake Telegram stopped', async () => !(await rig.call('GET', '/api/assistant/telegram')).running);
}

export async function telegram(rig) {
  const chat = { id: 7, type: 'private' }, from = { id: 7, first_name: 'Matrix' };
  const post = async (path, body) => (await fetch(rig.tgApi + path, { method: 'POST', body: JSON.stringify(body) })).json();
  const calls = async () => (await (await fetch(rig.tgApi + '/__requests')).json()).filter(c => c.method !== 'getUpdates');
  const message = text => post('/__push', { chat, from, text });
  await rig.call('PUT', '/api/settings/clawbot/telegram', { bot_token: '123456789:' + 'A'.repeat(35) });
  await rig.call('PUT', '/api/settings/clawbot', { enabled: true, debounce_ms: 50, quiet_while_in_ppm: false, card_desk: true });
  await until('fake Telegram bridge', async () => (await rig.call('GET', '/api/assistant/telegram')).running);
  const connect = await rig.call('POST', '/api/settings/clawbot/telegram/connect');
  await message('/start ' + /start=([A-Za-z0-9_-]+)/.exec(connect.url)[1]);
  await until('fake Telegram pairing', async () => (await calls()).some(c => c.method === 'sendMessage' && c.body.text.includes('Connected')));
  return async (item, action) => {
    let start = (await calls()).length;
    const trace = { cardId: item.cardId, kind: item.kind, provider: item.provider, action, start, phases: [] };
    const phase = async name => trace.phases.push({ name, at: Date.now(), requestCount: (await calls()).length });
    const save = async () => writeFileSync(join(rig.out, `telegram-${item.cardId}.json`), JSON.stringify({ ...trace, status: item.status(), calls: (await calls()).slice(trace.start) }, null, 2));
    try {
      await phase('before-stop');
      assert.equal((await rig.call('GET', '/api/assistant/telegram')).running, false, 'stop Telegram before creating this proposal');
      await phase('stopped');
      start = (await calls()).length;
      trace.selectionStart = start;
      // Restore held state after stopping too: the old delivery must not overwrite it.
      rig.db.prepare("UPDATE assistant_cards SET outbound='held' WHERE id=?").run(item.cardId);
      rig.db.exec("UPDATE manager_chats SET telegram_detail='full'");
      await rig.call('PUT', '/api/settings/clawbot', { enabled: true, card_desk: true });
      await until('fake Telegram restarted', async () => (await rig.call('GET', '/api/assistant/telegram')).running);
      await phase('restarted');
      await message('/cards');
      const sent = await until('Telegram rules buttons', async () => (await calls()).slice(start).find(c =>
        ['sendMessage', 'editMessageText'].includes(c.method) && c.body.text.includes(item.cardTitle) && c.body.text.includes(item.cardId) && c.body.reply_markup));
      sent.message_id ??= sent.body.message_id;
      trace.selected = sent;
      const buttons = sent.body.reply_markup.inline_keyboard.flat();
      const button = buttons.find(b => (action === 'approve' ? /Approve/i : /Revert|Keep rules/i).test(b.text));
      assert.ok(button?.callback_data, 'server minted Telegram decision button');
      const callbackId = randomUUID();
      trace.callbackId = callbackId;
      await post('/__push_callback', { id: callbackId, from, data: button.callback_data, message: { message_id: sent.message_id, chat } });
      await phase('callback-pushed');
      await until('Telegram decision result', async () => {
        const answer = (await calls()).slice(start).find(c => c.method === 'answerCallbackQuery' && c.body.callback_query_id === callbackId);
        if (!answer) return false;
        assert.equal(answer.body.text, action === 'approve' ? 'Change approved.' : 'Change reverted.', 'Telegram callback result');
        return ['answered', 'resolved'].includes(item.status());
      });
      await until('Telegram closed card buttons removed', async () => (await calls()).slice(start).some(c =>
        ['editMessageText', 'editMessageReplyMarkup'].includes(c.method) && c.body.message_id === sent.message_id && !(c.body.reply_markup?.inline_keyboard ?? []).flat().some(b => b.callback_data === button.callback_data)));
    } finally { await save(); }
  };
}

import assert from 'node:assert/strict';
import { until } from './rules-matrix-runtime.mjs';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';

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
    const start = (await calls()).length;
    // Restore a held outbound card, as after restart, then ask the real desk to show it.
    rig.db.prepare("UPDATE assistant_cards SET outbound='held' WHERE id=?").run(item.cardId);
    rig.db.exec("UPDATE manager_chats SET telegram_detail='full'");
    // A new desk restores stored held cards once per paired chat, like server startup.
    await rig.call('PUT', '/api/settings/clawbot', { enabled: false });
    await until('fake Telegram stopped', async () => !(await rig.call('GET', '/api/assistant/telegram')).running);
    await rig.call('PUT', '/api/settings/clawbot', { enabled: true, card_desk: true });
    await until('fake Telegram restarted', async () => (await rig.call('GET', '/api/assistant/telegram')).running);
    await message('/cards');
    const sent = await until('Telegram rules buttons', async () => (await calls()).slice(start).find(c =>
      ['sendMessage', 'editMessageText'].includes(c.method) && c.body.text.includes(`Matrix ${item.kind} ${item.provider}`) && c.body.reply_markup)).catch(async error => {
        writeFileSync(join(rig.out, `telegram-${item.cardId}.json`), JSON.stringify((await calls()).slice(start).map(c => ({ method: c.method, text: c.body?.text, buttons: c.body?.reply_markup?.inline_keyboard?.flat().map(b => b.text) })), null, 2));
        throw error;
      });
    sent.message_id ??= sent.body.message_id;
    const buttons = sent.body.reply_markup.inline_keyboard.flat();
    const button = buttons.find(b => (action === 'approve' ? /Approve/i : /Revert|Keep rules/i).test(b.text));
    assert.ok(button?.callback_data, 'server minted Telegram decision button');
    await post('/__push_callback', { from, data: button.callback_data, message: { message_id: sent.message_id, chat } });
    await until('Telegram decision result', async () => {
      const answers = (await calls()).slice(start).filter(c => c.method === 'answerCallbackQuery');
      const error = answers.find(c => c.body.show_alert);
      assert.ok(!error, error?.body.text);
      return ['answered', 'resolved'].includes(item.status());
    });
    await until('Telegram closed card buttons removed', async () => (await calls()).slice(start).some(c =>
      ['editMessageText', 'editMessageReplyMarkup'].includes(c.method) && c.body.message_id === sent.message_id && !(c.body.reply_markup?.inline_keyboard ?? []).flat().some(b => b.callback_data === button.callback_data)));
  };
}

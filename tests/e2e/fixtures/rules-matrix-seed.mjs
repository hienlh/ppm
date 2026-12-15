import assert from 'node:assert/strict';
import { createHash, randomUUID } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { assistantPropose } from './rules-matrix-assistant.mjs';

export const kinds = ['manager-plain', 'manager-bound', 'glossary', 'child_rules', 'agent-own', 'agent-starting', 'reports', 'dept', 'project', 'global', 'assistant-global', 'assistant-project'];
export const surfaces = ['desktop-1440', 'phone-390', 'settings', 'rules', 'telegram', 'assistant-tool', 'layer-api'];
export function unavailable(kind, surface) {
  if (surface === 'settings' && !kind.startsWith('manager-') && !kind.startsWith('assistant-')) return 'Manager chats dialog exposes manager rules only';
  if (surface === 'rules' && ['glossary', 'child_rules'].includes(kind)) return 'Held project files have no org Rules screen layer';
  return null;
}
export const sha = text => createHash('sha256').update(text).digest('hex');

// Seed only the fresh database returned by the scratch harness. Original IDs deliberately stay in
// membership, layers and cards when Codex receives its thread ID (the first-turn production behavior).
export async function seed(rig, kind, provider, migration = 'before-original') {
  const { db, project } = rig;
  const run = (sql, ...args) => db.prepare(sql).run(...args);
  const manager = randomUUID(), agent = randomUUID(), child = randomUUID(), thread = randomUUID();
  const dept = randomUUID();
  let cardId = randomUUID();
  const base = kind === 'agent-starting' ? '' : '- Keep changes reviewable';
  const proposed = [base, '- Matrix proposed rule'].filter(Boolean).join('\n') + (kind.startsWith('assistant-') ? '\n' : '');
  db.exec('DELETE FROM assistant_cards; DELETE FROM org_rules; DELETE FROM org_members; DELETE FROM org_departments; DELETE FROM manager_chats;');
  run('INSERT OR IGNORE INTO projects(path,name,sort_order) VALUES(?,?,0)', project, 'matrix');
  run("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org',?)", JSON.stringify({ enabled: true }));
  for (const [id, title] of [[manager, 'Matrix manager'], [agent, 'Matrix agent'], [child, 'Matrix receiver']]) {
    run('INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,?)', id, 'matrix', title, new Date().toISOString());
    if (provider === 'codex') run('INSERT INTO codex_sessions(id,thread_id) VALUES(?,NULL)', id);
  }
  run("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?,?,?,?,'user',1)", project, project, manager, provider);
  run('INSERT INTO org_departments(id,project_key,name,created_at) VALUES(?,?,?,1)', dept, project, 'Matrix department');
  for (const [id, superior, title] of [[agent, manager, 'Matrix agent'], [child, agent, 'Matrix receiver']]) {
    run("INSERT INTO org_members(session_id,provider_id,project_key,title,icon,superior_session_id,department_id,created_by_kind,created_at,updated_at) VALUES(?,?,?,?,?,?,?,'user',1,1)", id, provider, project, title, 'bot', superior, dept);
  }
  const owner = kind.startsWith('manager-') || kind === 'project' ? manager : agent;
  const migrate = () => {
    if (provider === 'codex') run('UPDATE codex_sessions SET thread_id=? WHERE id=?', thread, owner);
  };
  if (migration.startsWith('after')) migrate();
  const held = ['glossary', 'child_rules'].includes(kind);
  const scopeKind = kind.startsWith('assistant-') ? kind.slice(10) : kind.startsWith('manager-') ? 'project' : kind.startsWith('agent-') ? 'self' : kind;
  // ppm/308: fresh layers use the original PPM ID even when proposed after migration.
  const layerId = ['self', 'reports'].includes(scopeKind)
    ? owner
    : scopeKind === 'dept' ? dept : scopeKind === 'global' ? '*' : project;
  let hash = held || kind === 'manager-plain' ? sha(proposed) : 'b:' + sha(`${scopeKind}/${layerId}\0${base}\0${proposed}`);
  mkdirSync(join(project, '.ppm'), { recursive: true });
  const file = held ? kind === 'glossary' ? 'glossary.md' : 'child.md' : 'manager.md';
  const store = kind === 'glossary' ? 'card_glossaries' : 'child_rules';
  writeFileSync(join(project, '.ppm', file), held ? proposed : base);
  if (held) {
    run('INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)', store, JSON.stringify({ [project]: { approved: base, pendingHash: hash } }));
  } else {
    run('INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at) VALUES(?,?,?,?,?,?,1,1)', scopeKind, layerId, base, base, proposed, hash);
    if (scopeKind === 'project') run('UPDATE manager_chats SET rules_approved=?,rules_accepted=?,rules_proposed=?,rules_pending_hash=? WHERE project_key=?', base, base, proposed, hash, project);
  }
  const payload = { rulesHash: hash, rulesComplete: true, projectName: 'matrix', changes: [{ op: 'add', line: '- Matrix proposed rule' }] };
  if (!kind.startsWith('manager-')) payload.rulesScope = { kind: scopeKind, id: layerId };
  run("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?,'rules_change',?,?,?,'',?,'open',?,?)", cardId, project, owner, `Matrix ${kind} ${provider}`, JSON.stringify(payload), Date.now(), Date.now());
  let cardTitle = `Matrix ${kind} ${provider}`;
  const logKey = scopeKind === 'global' ? 'manager_rules.global' : `manager_rules.project:${project}`;
  const logCount = () => db.prepare('SELECT count(*) AS n FROM assistant_setting_changes WHERE key=?').get(logKey).n;
  const logsBefore = kind.startsWith('assistant-') ? logCount() : 0;
  if (kind.startsWith('assistant-')) {
    await rig.call('PUT', '/api/assistant/settings', { permission_mode: 'full', rule_changes_need_approval: false, settings_tools: true });
    run('DELETE FROM assistant_cards WHERE id=?', cardId);
    db.exec('UPDATE org_rules SET proposed=NULL,pending_hash=NULL; UPDATE manager_chats SET rules_proposed=NULL,rules_pending_hash=NULL;');
    const card = await assistantPropose(rig, scopeKind);
    cardId = card.id;
    cardTitle = card.title;
    hash = JSON.parse(card.payload_json).rulesHash;
    assert.equal(db.prepare('SELECT accepted FROM org_rules WHERE scope_kind=? AND scope_id=?').get(scopeKind, layerId).accepted, base, 'proposal cannot apply itself');
  }
  if (!migration.startsWith('after')) migrate();
  const requestId = provider === 'codex' && ['self', 'reports'].includes(scopeKind)
    ? migration.endsWith('thread') ? thread : owner : layerId;
  return {
    kind, provider, migration, cardId, cardTitle, scopeKind, layerId, requestId, hash, base, proposed, owner, thread,
    subject: scopeKind === 'reports' ? child : provider === 'codex' ? thread : owner,
    status: () => db.prepare('SELECT status FROM assistant_cards WHERE id=?').get(cardId)?.status,
    check(action) {
      assert.ok(['answered', 'resolved'].includes(this.status()), 'rules card closed');
      if (kind.startsWith('assistant-')) assert.equal(logCount(), logsBefore + (action === 'approve' ? 1 : 0), 'only approved changes enter undo history');
      const expected = action === 'approve' ? proposed : base;
      if (held) {
        const state = JSON.parse(db.prepare('SELECT value FROM settings WHERE key=?').get(store).value)[project];
        assert.equal(state.pendingHash ?? null, null, 'held hash cleared');
        assert.equal(state.approved.trim(), expected, 'held approved text');
        assert.equal(readFileSync(join(project, '.ppm', file), 'utf8').trim(), expected, 'held file text');
      } else {
        const rows = db.prepare('SELECT accepted,proposed,pending_hash FROM org_rules WHERE scope_kind=? AND scope_id IN (?,?)').all(scopeKind, layerId, thread);
        assert.equal(rows.length, 1, 'one rules layer, no duplicate after migration');
        assert.equal(rows[0].accepted ?? '', expected, 'accepted layer text');
        assert.equal(rows[0].proposed, null, 'proposal cleared');
        assert.equal(rows[0].pending_hash, null, 'hash cleared');
        if (scopeKind === 'project') assert.equal(readFileSync(join(project, '.ppm', file), 'utf8').trim(), expected.trim(), 'manager file text');
      }
    },
  };
}

WITH matched AS (
    SELECT t.*, p.name project, coalesce(st.base_group,'not_started') base_group, st.closed_as,
        coalesce(st.name,'') status_name, m.name waiting_on_name,
        CASE WHEN t.due_date <= :today THEN 0 WHEN t.due_date <= date(:today,'+1 day') THEN 1
             WHEN t.due_date <= date(:today,'+6 days') THEN 2 ELSE 3 END due_floor,
        CASE t.urgency WHEN 'now' THEN 0 WHEN 'today' THEN 1 WHEN 'week' THEN 2 ELSE 3 END stored_urgency,
        (t.snoozed_until IS NOT NULL OR t.snooze_until_change) has_snooze,
        (t.snoozed_until <= :today OR (t.snooze_until_change AND EXISTS (
            SELECT 1 FROM task_links l JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
            WHERE l.task_id=t.id AND l.kind IN ('pr','jira') AND s.project_key=t.project_key
              AND s.snooze_changed_at > coalesce(t.snoozed_at,0)))) woke
    FROM tasks t JOIN projects p ON t.project_key=p.path
    JOIN task_projects tp ON tp.project_key=t.project_key AND tp.enabled=1
    LEFT JOIN task_statuses st ON t.status_id=st.id
    LEFT JOIN task_members m ON m.id=t.waiting_on_member_id AND m.project_key=t.project_key AND m.id<>'me'
    WHERE (:parent IS NULL OR t.parent_id=:parent) AND (:id IS NULL OR t.id=:id) AND (:deleted OR t.deleted_at IS NULL) AND (:project='all' OR p.name=:project)
      AND (:closed OR coalesce(st.base_group,'')<>'closed')
      AND (:groups='[]' OR st.base_group IN (SELECT value FROM json_each(:groups)))
      AND (:types='[]' OR t.type IN (SELECT value FROM json_each(:types)))
      AND (:person='' OR t.assignee_member_id=:person OR t.waiting_on_member_id=:person)
      AND (:tag='' OR EXISTS (SELECT 1 FROM json_each(t.tags_json) WHERE value=:tag))
      AND (:session='' OR t.working_session_id=:session OR t.working_session_id=:session_alt)
      AND (:text='' OR instr(lower(t.title),:text) OR instr(lower(t.why),:text)
           OR instr(lower(t.next_step),:text) OR instr(lower(t.notes),:text))
), visible AS (
    SELECT *, min(due_floor,stored_urgency) effective_index,
        base_group<>'closed' AND has_snooze AND NOT coalesce(woke,0) snoozed
    FROM matched
)
SELECT json_object(
    'id',id,'projectKey',project_key,'number',number,'title',title,'type',type,'statusId',status_id,
    'urgency',urgency,'importance',importance,'rank',rank,'why',why,'nextStep',next_step,
    'notes',notes,'dueDate',due_date,'tags',json(coalesce(tags_json,'[]')),
    'assigneeMemberId',assignee_member_id,'waitingOnMemberId',waiting_on_member_id,'waitingSince',waiting_since,
    'parentId',parent_id,'workingSessionId',working_session_id,'decision',json(decision_json),
    'fields',json(coalesce(fields_json,'{}')),
    'links',json((SELECT json_group_array(json_object('kind',kind,'ref',ref,'label',label)) FROM
                 (SELECT kind,ref,label FROM task_links WHERE task_id=visible.id ORDER BY position,added_at))),
    'dueAt',json((SELECT json_object('at',at_local,'timezone',timezone,'atMs',at_ms,'scheduleId',schedule_id) FROM task_milestones
             WHERE task_id=visible.id AND kind='due' LIMIT 1)),
    'milestones',json((SELECT json_group_array(json_object('id',id,'label',label,'at',at_local,'timezone',timezone,'atMs',at_ms,'scheduleId',schedule_id)) FROM
                 (SELECT id,label,at_local,timezone,at_ms,schedule_id FROM task_milestones WHERE task_id=visible.id AND kind='milestone' ORDER BY at_ms,label))),
    'result',CASE WHEN result_text IS NOT NULL THEN json_object('text',result_text,'at',coalesce(result_at,updated_at),'by',coalesce(result_by,'')) END,
    'handedOffAt',handed_off_at,'snoozedUntil',snoozed_until,'snoozeUntilChange',json(iif(snooze_until_change,'true','false')),
    'snoozedAt',snoozed_at,'resurfacedAt',resurfaced_at,'revision',revision,'createdAt',created_at,
    'updatedAt',updated_at,'closedAt',closed_at,'deletedAt',deleted_at,'baseGroup',base_group,'closedAs',closed_as,
    'effectiveUrgency',json_extract('["now","today","week","later"]','$['||effective_index||']'),
    'urgencyRaised',json(iif(effective_index<stored_urgency,'true','false')),
    'snoozed',json(iif(snoozed,'true','false')),
    'resurfacedToday',json(iif(base_group<>'closed' AND ((has_snooze AND woke) OR date(resurfaced_at/1000,'unixepoch','localtime')=:today),'true','false')),
    'project',project,'ref',project||'/'||number,'statusName',status_name,'waitingOnName',waiting_on_name)
FROM visible WHERE :snoozed OR NOT snoozed
ORDER BY effective_index,CASE importance WHEN 'must' THEN 0 WHEN 'should' THEN 1 ELSE 2 END,rank,project_key,number

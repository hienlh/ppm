/**
 * The demo team of the agent org chart e2e: project alpha with a manager chat, two departments,
 * three agents (one below another), chats the agents started and a task one of them is working on;
 * project beta with no manager and one agent that reports straight to the Assistant.
 */
import { getDb, setSessionMetadata, setSessionProvider, setSessionTitle } from "../../../src/services/db.service";
import { projectKey } from "../../../src/services/project-name-for-path";
import { createTask } from "../../../src/services/ppm-tasks/ppm-tasks.service";
import { updateTask } from "../../../src/services/ppm-tasks/ppm-tasks.service";
import { setTasksEnabled } from "../../../src/services/ppm-tasks/ppm-tasks-projects.service";
import { recordSpawn } from "../../../src/services/session-collab/session-links.service";
import { orgService } from "../../../src/services/org/org.service";
import { createSessionSchedule } from "../../../src/services/session-schedules/session-schedule-save";
import type { WriteContext } from "../../../src/shared/ppm-tasks";

const USER: WriteContext = { actor: { kind: "user", label: "You" }, via: "ppm" };

export function seedChat(project: string, path: string, title: string): string {
  const id = crypto.randomUUID();
  setSessionMetadata(id, project, path);
  setSessionProvider(id, "claude");
  setSessionTitle(id, title);
  return id;
}

export function seedOrgChart({ alpha, beta }: { alpha: string; beta: string }) {
  setTasksEnabled(alpha, true, USER);
  const manager = seedChat("alpha", alpha, "QL Alpha");
  getDb().query("INSERT INTO manager_chats (project_key, project_path, session_id, provider_id, assigned_by, assigned_at) VALUES (?, ?, ?, 'claude', 'user', 1)")
    .run(projectKey(alpha), alpha, manager);

  const review = orgService.addDepartment({ project: "alpha", name: "Review" });
  const release = orgService.addDepartment({ project: "alpha", name: "Release" });

  const reviewer = seedChat("alpha", alpha, "QL Review PR");
  orgService.addMember({ project: "alpha", sessionId: reviewer, title: "Reviews pull requests", icon: "git-pull-request", departmentId: review.id });
  const releaser = seedChat("alpha", alpha, "QL Release");
  orgService.addMember({ project: "alpha", sessionId: releaser, title: "Ships patch releases", icon: "arrow-up-circle", departmentId: release.id });
  const junior = seedChat("alpha", alpha, "QL Junior reviewer");
  orgService.addMember({ project: "alpha", sessionId: junior, title: "Reviews small pull requests", icon: "search", superiorSessionId: reviewer, departmentId: review.id });

  const chat91 = seedChat("alpha", alpha, "Review PR 91");
  const chat93 = seedChat("alpha", alpha, "Review PR 93");
  recordSpawn(chat91, reviewer);
  recordSpawn(chat93, reviewer);
  const chatRelease = seedChat("alpha", alpha, "Release 0.26.40");
  recordSpawn(chatRelease, releaser);

  createSessionSchedule({ target_session_id: reviewer, name: "Review queue scan", cron_expr: "*/30 * * * *", timezone: "Europe/London", prompt: "Look at the open pull requests." });
  const task = createTask({ projectKey: projectKey(alpha), title: "Review PR #91 of Thang" }, USER);
  updateTask(task.id, { workingSessionId: reviewer }, task.revision, USER);

  const mail = seedChat("beta", beta, "QL Mail");
  orgService.addMember({ project: "beta", sessionId: mail, title: "Filters and summarises email", icon: "send" });

  // Plain chats the Add agent form can offer as "existing chat".
  const plainA = seedChat("alpha", alpha, "Investigate flaky login test");
  const plainB = seedChat("alpha", alpha, "Draft the release notes");
  return {
    manager, reviewer, releaser, junior, mail, chat91, chat93, chatRelease, plainA, plainB,
    departments: { review: review.id, release: release.id },
  };
}

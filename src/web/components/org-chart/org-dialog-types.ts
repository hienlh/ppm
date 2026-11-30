/** What the chart can be asked to open on top of itself; one at a time, held by `OrgChartApp`. */
export type OrgDialog =
  /** Add agent: for an existing chat, under a superior, in a project — each optional. */
  | { kind: "add"; project?: string; sessionId?: string; superiorSessionId?: string; title?: string; providerId?: string; manager?: boolean }
  /** Edit an agent's title and icon. */
  | { kind: "profile"; id: string }
  | { kind: "superior"; id: string }
  | { kind: "department"; id: string }
  /** Create, rename, set the head of and delete a project's departments. */
  | { kind: "departments"; project: string }
  | { kind: "remove"; id: string };

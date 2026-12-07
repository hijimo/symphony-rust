// Requirement flow carried by GitLab issues (harness refactor design §3, §4).

export type Stage =
  | 'intent'
  | 'intent_review'
  | 'spec'
  | 'spec_review'
  | 'plan'
  | 'plan_review'
  | 'todo'
  | 'in_progress'
  | 'merging'
  | 'merge_review';

export type Gate = 'G1' | 'G2' | 'G3';
export type Track = 'full' | 'plan' | 'fast';
export type Kind = 'feature' | 'bug';

export interface Milestone {
  id: number;
  iid: number;
  title: string;
  state: string;
  dueDate: string | null;
}

export interface TaskNode {
  iid: number;
  title: string;
  closed: boolean;
  webUrl: string | null;
  labels: string[];
}

export interface MergeRequestRow {
  iid: number;
  title: string;
  state: string;
  sourceBranch: string;
  targetBranch: string;
  webUrl: string;
  sha: string | null;
  draft: boolean;
  description: string;
  mergedAt: string | null;
  final: boolean;
}

export interface Approval {
  id: number;
  gate: Gate;
  contentHash: string;
  snapshotNoteId: number | null;
  approvedBy: number | null;
  approverName: string;
  approvedAt: string;
  invalidatedAt: string | null;
  invalidatedReason: string | null;
}

export interface RequirementEvent {
  kind: string;
  gate: string | null;
  actor: number | null;
  detail: string | null;
  createdAt: string;
}

export interface RunRecord {
  run_id: string;
  stage?: string | null;
  outcome: string;
  reason?: string | null;
  credit_used?: number;
  started_at?: string | null;
  ended_at?: string | null;
  last_message?: string | null;
  [key: string]: unknown;
}

export interface CurrentRun {
  state: string;
  startedAt: string;
  lastEventAt: string | null;
  creditUsed: number;
  currentCommand: string | null;
  lastMessage: string | null;
}

export interface RequirementDetail {
  iid: number;
  title: string;
  description: string;
  webUrl: string;
  state: 'opened' | 'closed' | string;
  stage: Stage | null;
  labels: string[];
  track: Track;
  kind: Kind;
  blocked: boolean;
  failed: boolean;
  cancelled: boolean;
  milestone: Milestone | null;
  author: string;
  assignees: string[];
  createdAt: string;
  updatedAt: string;
  defaultBranch: string;
  spec: string | null;
  taskList: string | null;
  workpad: string | null;
  /** Latest merger comment; in Merge Review it lists the protected paths. */
  mergeCheck?: string | null;
  tasks: TaskNode[];
  mergeRequests: MergeRequestRow[];
  integrationBranch: { name: string; exists: boolean; behindBy: number | null } | null;
  currentRun: CurrentRun | null;
  runs: RunRecord[];
  creditTotal: number;
  approvals: Approval[];
  mergeConfirmations: { headSha: string; confirmerName: string; confirmedAt: string }[];
  events: RequirementEvent[];
  alerts: { kind: string; message: string; since: string }[];
}

export interface RequirementRow {
  iid: number;
  title: string;
  stage: Stage | null;
  labels: string[];
  blocked: boolean;
  failed: boolean;
  webUrl: string;
  author: string;
  assignees: string[];
  updatedAt: string;
}

export interface GateChange {
  gate: Gate;
  approvedHash: string | null;
  approvedBy: string | null;
  snapshotNoteId: number | null;
  currentHash: string | null;
  currentText: string | null;
}

export interface Review {
  iid: number;
  title: string;
  webUrl: string;
  stage: Stage | null;
  labels: string[];
  gate: Gate | null;
  content: string | null;
  contentHash: string | null;
  canDecide: boolean;
  approvers: string[];
  admission: string | null;
  architectureImpact: string | null;
  tasks: TaskNode[];
  approvalBlocked: boolean;
  changes: GateChange[];
}

export type InboxKind =
  | 'gate'
  | 'approval_changed'
  | 'question'
  | 'failed'
  | 'merge_review'
  | 'intent_draft'
  | 'merged';

export interface InboxItem {
  projectId: number;
  projectName: string;
  iid: number;
  title: string;
  webUrl: string;
  kind: InboxKind;
  gate: Gate | null;
  stage: Stage | null;
  since: string;
  overdue: boolean;
  canAct: boolean;
  message: string | null;
  assignees: string[];
}

export interface InboxAlert {
  projectId: number;
  projectName: string;
  iid: number | null;
  kind: string;
  message: string;
  since: string;
}

export interface Inbox {
  items: InboxItem[];
  alerts: InboxAlert[];
}

export interface Draft {
  kind: Kind;
  title: string;
  description: string;
}

export interface ChatMessage {
  role: 'user' | 'assistant';
  content: string;
}

export interface NewContext {
  architecture: { present: boolean; path: string; blobId: string | null; documents: string[] };
  milestones: Milestone[];
  templates: { feature: string; bug: string };
  canChoosePlanTrack: boolean;
  aiAvailable: boolean;
}

export interface SimilarIssue {
  iid: number;
  title: string;
  state: string;
  stage: Stage | null;
  webUrl: string;
  score: number;
}

export interface SubmitRequest {
  kind: Kind;
  title: string;
  description: string;
  track: 'full' | 'plan';
  milestoneId?: number | null;
  assignee?: string | null;
  dependsOn?: number[];
}

export interface HarnessSettings {
  mcpServers: Record<string, unknown>[];
  verifyCommand: string | null;
  protectedPaths: string[];
  maxToolRuntimeMs: number | null;
  hasHarnessToken: boolean;
  harnessUser: string | null;
  sameIdentity: boolean;
}

export interface HarnessSettingsUpdate {
  mcpServers?: Record<string, unknown>[];
  verifyCommand?: string;
  protectedPaths?: string[];
  maxToolRuntimeMs?: number;
  harnessToken?: string;
}

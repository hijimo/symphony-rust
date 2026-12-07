// Requirement flow API (web-platform `handlers/requirements.rs`).
import client from './client';
import type { ResponseData } from '../types';
import type {
  ChatMessage,
  Draft,
  Gate,
  HarnessSettings,
  HarnessSettingsUpdate,
  Inbox,
  NewContext,
  RequirementDetail,
  RequirementRow,
  Review,
  SimilarIssue,
  Stage,
  SubmitRequest,
} from '../types/requirements';

const base = (projectId: number) => `/projects/${projectId}/requirements`;

async function get<T>(url: string, params?: Record<string, unknown>): Promise<T> {
  const res = await client.get<ResponseData<T>>(url, { params });
  return res.data.data;
}

async function post<T>(url: string, body: unknown = {}, timeout?: number): Promise<T> {
  const res = await client.post<ResponseData<T>>(url, body, timeout ? { timeout } : undefined);
  return res.data.data;
}

export interface Moved {
  iid: number;
  stage: Stage | null;
}

export const listRequirements = (projectId: number, state?: 'opened' | 'closed') =>
  get<RequirementRow[]>(base(projectId), state ? { state } : undefined);

export const getRequirement = (projectId: number, iid: number) =>
  get<RequirementDetail>(`${base(projectId)}/${iid}`);

export const getReview = (projectId: number, iid: number) => get<Review>(`${base(projectId)}/${iid}/review`);

export const approve = (projectId: number, iid: number, gate: Gate, contentHash: string) =>
  post<Moved>(`${base(projectId)}/${iid}/approve`, { gate, contentHash });

export const requestChanges = (projectId: number, iid: number, gate: Gate, opinion: string) =>
  post<Moved>(`${base(projectId)}/${iid}/request-changes`, { gate, opinion });

export const reject = (projectId: number, iid: number, reason: string) =>
  post<Moved>(`${base(projectId)}/${iid}/reject`, { reason });

export const acceptChange = (projectId: number, iid: number, hashes: Partial<Record<Gate, string>>) =>
  post<Moved>(`${base(projectId)}/${iid}/accept-change`, { hashes });

export const sendBack = (projectId: number, iid: number, to: 'spec' | 'plan', reason: string) =>
  post<Moved>(`${base(projectId)}/${iid}/send-back`, { to, reason });

export const cancelRequirement = (projectId: number, iid: number, reason: string) =>
  post<{ iid: number; closedMrs: string[]; closedTasks: string[]; integrationBranch: string | null }>(
    `${base(projectId)}/${iid}/cancel`,
    { reason },
    60_000,
  );

export async function deleteIntegrationBranch(projectId: number, iid: number): Promise<void> {
  await client.delete(`${base(projectId)}/${iid}/integration-branch`);
}

export const mergeConfirm = (projectId: number, iid: number, heads: string[]) =>
  post<Moved>(`${base(projectId)}/${iid}/merge-confirm`, { heads });

export const mergeSendBack = (projectId: number, iid: number, reason: string) =>
  post<Moved>(`${base(projectId)}/${iid}/merge-send-back`, { reason });

export const retryRequirement = (projectId: number, iid: number) => post<Moved>(`${base(projectId)}/${iid}/retry`);

export const answerQuestion = (projectId: number, iid: number, answer: string) =>
  post<Moved>(`${base(projectId)}/${iid}/answer`, { answer });

/** Regenerate the admission check (opening the G1 page, design §4.2). */
export const refreshAdmission = (projectId: number, iid: number) =>
  post<{ iid: number; admission: string }>(`${base(projectId)}/${iid}/admission`, {}, 120_000);

export const getNewContext = (projectId: number) => get<NewContext>(`${base(projectId)}/new/context`);

export const findSimilar = (projectId: number, q: string, exclude?: number) =>
  get<SimilarIssue[]>(`${base(projectId)}/new/similar`, exclude ? { q, exclude } : { q });

export const chat = (projectId: number, body: { messages: ChatMessage[]; draft: Draft; iid?: number }) =>
  post<{ reply: string; draft: Draft; tools: string[] }>(`${base(projectId)}/new/chat`, body, 180_000);

export async function uploadAttachment(
  projectId: number,
  file: File,
): Promise<{ markdown: string; url: string; filename: string }> {
  const res = await client.post<ResponseData<{ markdown: string; url: string; filename: string }>>(
    `${base(projectId)}/new/upload`,
    file,
    { params: { filename: file.name }, headers: { 'Content-Type': 'application/octet-stream' }, timeout: 120_000 },
  );
  return res.data.data;
}

export const submitRequirement = (projectId: number, body: SubmitRequest) =>
  post<{ iid: number; webUrl: string; stage: Stage }>(base(projectId), body, 120_000);

export const resubmitRequirement = (projectId: number, iid: number, body: { title: string; description: string; kind?: string }) =>
  post<Moved>(`${base(projectId)}/${iid}/resubmit`, body, 120_000);

export const getInbox = (projectId?: number) => get<Inbox>('/inbox', projectId ? { projectId } : undefined);

export const resumeDispatch = (projectId: number) => post<{ resumed: boolean }>(`/projects/${projectId}/resume-dispatch`);

export const getHarnessSettings = (projectId: number) => get<HarnessSettings>(`/projects/${projectId}/harness-settings`);

export async function putHarnessSettings(projectId: number, body: HarnessSettingsUpdate): Promise<HarnessSettings> {
  const res = await client.put<ResponseData<HarnessSettings>>(`/projects/${projectId}/harness-settings`, body);
  return res.data.data;
}

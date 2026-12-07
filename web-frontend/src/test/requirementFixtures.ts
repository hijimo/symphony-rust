import { HttpResponse } from 'msw';
import type { RequirementDetail, Review } from '../types/requirements';

export const PID = 7;
export const IID = 42;

export const ok = (data: unknown) => HttpResponse.json({ success: true, retCode: '0', retMsg: 'ok', data });
export const fail = (status: number, msg: string) =>
  HttpResponse.json({ success: false, retCode: 'BIZ_003', retMsg: msg, data: null }, { status });

export const INTENT = '## 背景\n理赔人员每天要打电话查询进度。\n\n## 目标\n门户上能看到理赔进度。\n\n## 验收标准\n- [ ] 门户显示进度\n';

export function makeDetail(over: Partial<RequirementDetail> = {}): RequirementDetail {
  return {
    iid: IID,
    title: '门户显示理赔进度',
    description: INTENT,
    webUrl: 'http://gitlab.local/team/app/-/issues/42',
    state: 'opened',
    stage: 'in_progress',
    labels: ['In Progress', 'track:full'],
    track: 'full',
    kind: 'feature',
    blocked: false,
    failed: false,
    cancelled: false,
    milestone: null,
    author: 'alice',
    assignees: [],
    createdAt: '2026-11-20T00:00:00Z',
    updatedAt: '2026-11-25T00:00:00Z',
    defaultBranch: 'main',
    spec: null,
    taskList: null,
    workpad: null,
    tasks: [{ iid: 43, title: '后端接口', closed: true, webUrl: null, labels: ['status/review'] }],
    mergeRequests: [
      {
        iid: 9,
        title: '门户显示进度',
        state: 'opened',
        sourceBranch: 'integration/42-progress',
        targetBranch: 'main',
        webUrl: 'http://gitlab.local/team/app/-/merge_requests/9',
        sha: 'abcdef1234567890',
        draft: false,
        description: '',
        mergedAt: null,
        final: true,
      },
    ],
    integrationBranch: { name: 'integration/42-progress', exists: true, behindBy: 3 },
    currentRun: {
      state: 'in_progress',
      startedAt: '2026-11-25T08:00:00Z',
      lastEventAt: '2026-11-25T08:05:00Z',
      creditUsed: 1.5,
      currentCommand: 'cargo test',
      lastMessage: 'running tests',
    },
    runs: [{ run_id: 'r1', stage: 'doc:spec', outcome: 'finished', credit_used: 1, started_at: '2026-11-24T08:00:00Z' }],
    creditTotal: 1,
    approvals: [],
    mergeConfirmations: [],
    events: [],
    alerts: [],
    ...over,
  };
}

export function makeReview(over: Partial<Review> = {}): Review {
  return {
    iid: IID,
    title: '门户显示理赔进度',
    webUrl: 'http://gitlab.local/team/app/-/issues/42',
    stage: 'in_progress',
    labels: [],
    gate: null,
    content: null,
    contentHash: null,
    canDecide: false,
    approvers: [],
    admission: null,
    architectureImpact: null,
    tasks: [],
    approvalBlocked: false,
    changes: [],
    ...over,
  };
}

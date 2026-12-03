import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ThemeProvider } from '@mui/material/styles';
import { http } from 'msw';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import theme from '../../../theme';
import { server } from '../../../test/mocks/server';
import { IID, INTENT, PID, fail, makeReview, ok } from '../../../test/requirementFixtures';
import ApprovalPanel from '../ApprovalPanel';
import type { Review } from '../../../types/requirements';

const base = `*/api/projects/${PID}/requirements/${IID}`;

function renderPanel(review: Review, onDone = vi.fn()) {
  render(
    <ThemeProvider theme={theme}>
      <ApprovalPanel projectId={PID} review={review} onDone={onDone} />
    </ThemeProvider>,
  );
  return onDone;
}

describe('ApprovalPanel', () => {
  let calls: { path: string; body: unknown }[];
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
    calls = [];
    const record = (path: string) =>
      http.post(`${base}/${path}`, async ({ request }) => {
        calls.push({ path, body: await request.json() });
        return ok({ iid: IID, stage: 'spec' });
      });
    server.use(record('approve'), record('request-changes'), record('reject'), record('accept-change'), record('send-back'));
  });

  it('approves G1 with the hash of the reviewed content and shows the admission check', async () => {
    const onDone = renderPanel(
      makeReview({
        stage: 'intent_review',
        gate: 'G1',
        content: INTENT,
        contentHash: 'sha256:abc',
        canDecide: true,
        admission: '### 查重\n与 #3 相关但不重复',
      }),
    );
    expect(screen.getByText('G1 审批：intent')).toBeInTheDocument();
    expect(screen.getByTestId('admission')).toHaveTextContent('与 #3 相关但不重复');
    expect(screen.getByText('门户上能看到理赔进度。')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '批准' }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(calls).toEqual([{ path: 'approve', body: { gate: 'G1', contentHash: 'sha256:abc' } }]);
  });

  it('requests changes with an opinion', async () => {
    renderPanel(makeReview({ stage: 'spec_review', gate: 'G2', content: '<!-- symphony:spec -->\n# Spec', contentHash: 'h', canDecide: true, architectureImpact: '- [ ] docs/architecture.md §5' }));
    expect(screen.getByTestId('architecture-impact')).toHaveTextContent('docs/architecture.md §5');
    await userEvent.click(screen.getByRole('button', { name: '要求修改' }));
    const submit = screen.getByRole('button', { name: '提交意见' });
    expect(submit).toBeDisabled();
    await userEvent.type(screen.getByLabelText('修改意见（会写入 issue 评论）'), '补充失败场景');
    await userEvent.click(submit);
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toEqual({ path: 'request-changes', body: { gate: 'G2', opinion: '补充失败场景' } });
  });

  it('only listed approvers see the decision buttons', () => {
    renderPanel(makeReview({ stage: 'plan_review', gate: 'G3', content: 'x', contentHash: 'h', canDecide: false, approvers: ['bob'] }));
    expect(screen.queryByRole('button', { name: '批准' })).not.toBeInTheDocument();
    expect(screen.getByText('仅 bob 可以处理 G3。')).toBeInTheDocument();
  });

  it('accepts changed content gate by gate or sends the requirement back', async () => {
    const onDone = renderPanel(
      makeReview({
        approvalBlocked: true,
        changes: [
          { gate: 'G1', approvedHash: 'sha256:old', approvedBy: 'alice', snapshotNoteId: 3, currentHash: 'sha256:new', currentText: INTENT },
        ],
      }),
    );
    expect(screen.getByTestId('change-G1')).toHaveTextContent('原审批人 alice');
    await userEvent.click(screen.getByRole('button', { name: '接受变更' }));
    await waitFor(() => expect(onDone).toHaveBeenCalled());
    expect(calls[0]).toEqual({ path: 'accept-change', body: { hashes: { G1: 'sha256:new' } } });

    await userEvent.click(screen.getByRole('button', { name: '退回到 Plan' }));
    await userEvent.type(screen.getByLabelText('退回理由'), 'Task 拆分有遗漏');
    await userEvent.click(screen.getByRole('button', { name: '退回' }));
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1]).toEqual({ path: 'send-back', body: { to: 'plan', reason: 'Task 拆分有遗漏' } });
  });

  it('shows the server error when the content changed meanwhile', async () => {
    server.use(http.post(`${base}/approve`, () => fail(409, 'intent 在你审阅之后变了，请刷新后重新审阅')));
    const onDone = renderPanel(makeReview({ stage: 'intent_review', gate: 'G1', content: INTENT, contentHash: 'h', canDecide: true }));
    await userEvent.click(screen.getByRole('button', { name: '批准' }));
    expect(await screen.findByText('intent 在你审阅之后变了，请刷新后重新审阅')).toBeInTheDocument();
    expect(onDone).not.toHaveBeenCalled();
  });
});

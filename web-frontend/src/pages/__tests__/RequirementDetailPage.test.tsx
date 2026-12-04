import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { ThemeProvider } from '@mui/material/styles';
import { http } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import theme from '../../theme';
import { server } from '../../test/mocks/server';
import { IID, INTENT, PID, makeDetail, makeReview, ok } from '../../test/requirementFixtures';
import RequirementDetailPage from '../projects/RequirementDetailPage';
import type { RequirementDetail, Review } from '../../types/requirements';

const base = `*/api/projects/${PID}/requirements/${IID}`;

function Where() {
  return <div data-testid="location">{useLocation().pathname + useLocation().search}</div>;
}

function renderPage() {
  render(
    <ThemeProvider theme={theme}>
      <MemoryRouter initialEntries={[`/projects/${PID}/requirements/${IID}`]}>
        <Routes>
          <Route path="/projects/:id/requirements/new" element={<Where />} />
          <Route path="/projects/:id/requirements/:iid" element={<RequirementDetailPage />} />
          <Route path="*" element={<Where />} />
        </Routes>
      </MemoryRouter>
    </ThemeProvider>,
  );
}

describe('RequirementDetailPage', () => {
  let detail: RequirementDetail;
  let review: Review;
  let calls: { path: string; body: unknown }[];
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
    detail = makeDetail();
    review = makeReview();
    calls = [];
    const record = (path: string) =>
      http.post(`${base}/${path}`, async ({ request }) => {
        calls.push({ path, body: await request.json() });
        return ok({ iid: IID, stage: null });
      });
    server.use(
      http.get(base, () => ok(detail)),
      http.get(`${base}/review`, () => ok(review)),
      record('send-back'),
      record('cancel'),
      record('merge-confirm'),
      record('merge-send-back'),
      record('retry'),
      record('answer'),
      record('admission'),
    );
  });

  it('shows Tasks, the integration branch, MRs, the current run and run records', async () => {
    renderPage();
    expect(await screen.findByText('#42 门户显示理赔进度')).toBeInTheDocument();
    expect(screen.getByText('开发中')).toBeInTheDocument();
    expect(screen.getByText('后端接口')).toBeInTheDocument();
    expect(screen.getByTestId('integration-branch')).toHaveTextContent('落后 main 3 个提交');
    expect(screen.getByText('最终 MR')).toBeInTheDocument();
    expect(screen.getByTestId('current-run')).toHaveTextContent('cargo test');
    expect(screen.getByTestId('runs')).toHaveTextContent('doc:spec');
  });

  it('sends a requirement in development back to Plan with a reason', async () => {
    renderPage();
    await userEvent.click(await screen.findByRole('button', { name: '退回到 Plan' }));
    await userEvent.type(screen.getByLabelText(/退回理由/), 'Task 拆分有遗漏');
    await userEvent.click(screen.getByRole('button', { name: '退回' }));
    await waitFor(() => expect(calls).toEqual([{ path: 'send-back', body: { to: 'plan', reason: 'Task 拆分有遗漏' } }]));
    expect(await screen.findByText('已退回')).toBeInTheDocument();
  });

  it('cancels with a reason', async () => {
    renderPage();
    await userEvent.click(await screen.findByRole('button', { name: '取消需求' }));
    await userEvent.type(screen.getByLabelText(/取消理由/), '不做了');
    await userEvent.click(screen.getByRole('button', { name: '取消需求' }));
    await waitFor(() => expect(calls[0]).toEqual({ path: 'cancel', body: { reason: '不做了' } }));
  });

  it('a Maintainer confirms the final MR heads in Merge Review', async () => {
    detail = makeDetail({ stage: 'merge_review', currentRun: null });
    renderPage();
    expect(await screen.findByTestId('merge-review')).toHaveTextContent('abcdef123456');
    await userEvent.click(screen.getByRole('button', { name: '确认合并' }));
    await waitFor(() => expect(calls[0]).toEqual({ path: 'merge-confirm', body: { heads: ['abcdef1234567890'] } }));
  });

  it('Merge Review shows the protected paths the merger found and links the diff', async () => {
    detail = makeDetail({
      stage: 'merge_review',
      currentRun: null,
      mergeCheck: '<!-- symphony:merge-check item=9 -->\n最终 MR 改动了受保护路径：\n- `scripts/verify.sh`',
    });
    renderPage();
    const panel = await screen.findByTestId('merge-review');
    expect(panel).toHaveTextContent('scripts/verify.sh');
    expect(panel).not.toHaveTextContent('symphony:merge-check');
    expect(within(panel).getByRole('link', { name: '查看 diff' })).toHaveAttribute(
      'href',
      'http://gitlab.local/team/app/-/merge_requests/9/diffs',
    );
  });

  it('a merged requirement reads as done although the Merging label stays', async () => {
    // Done is the closed issue (design §3.1); the merger leaves the label.
    detail = makeDetail({ state: 'closed', stage: 'merging', labels: ['Merging', 'track:full'], currentRun: null });
    renderPage();
    expect(await screen.findByText('已完成')).toBeInTheDocument();
    expect(screen.queryByText('合并中')).not.toBeInTheDocument();
  });

  it('a blocked merge shows the merger reason next to the answer box', async () => {
    detail = makeDetail({
      stage: 'merging',
      blocked: true,
      currentRun: null,
      mergeCheck: '<!-- symphony:merge-check item=5 -->\npipeline 52 失败：GitLab 上没有能运行它的 runner。',
    });
    renderPage();
    expect(await screen.findByText(/没有能运行它的 runner/)).toBeInTheDocument();
    expect(screen.getByLabelText('回答')).toBeInTheDocument();
  });

  it('answers the agent and retries failed requirements', async () => {
    detail = makeDetail({ blocked: true, failed: true });
    renderPage();
    await userEvent.type(await screen.findByLabelText('回答'), '从 claims 服务取');
    await userEvent.click(screen.getByRole('button', { name: '提交回答' }));
    await waitFor(() => expect(calls[0]).toEqual({ path: 'answer', body: { answer: '从 claims 服务取' } }));
    await userEvent.click(screen.getByRole('button', { name: '重试' }));
    await waitFor(() => expect(calls[1]).toEqual({ path: 'retry', body: {} }));
  });

  it('opening a G1 review regenerates the admission check and shows the approval panel', async () => {
    detail = makeDetail({ stage: 'intent_review', currentRun: null, integrationBranch: null, mergeRequests: [] });
    review = makeReview({ stage: 'intent_review', gate: 'G1', content: INTENT, contentHash: 'h', canDecide: true });
    renderPage();
    expect(await screen.findByTestId('approval-panel')).toBeInTheDocument();
    await waitFor(() => expect(calls.some((c) => c.path === 'admission')).toBe(true));
    expect(screen.queryByRole('button', { name: '退回到 Plan' })).not.toBeInTheDocument();
  });

  it('links an Intent requirement back to the conversation', async () => {
    detail = makeDetail({ stage: 'intent', currentRun: null });
    renderPage();
    await userEvent.click(await screen.findByRole('button', { name: '继续修改' }));
    expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/requirements/new?iid=${IID}`);
  });
});

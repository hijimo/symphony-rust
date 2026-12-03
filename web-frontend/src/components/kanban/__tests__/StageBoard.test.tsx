import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { ThemeProvider } from '@mui/material/styles';
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import theme from '../../../theme';
import { server } from '../../../test/mocks/server';
import { PID, makeFlow, stageKanban } from '../../../test/workbenchFixtures';
import StageBoard, { isRequirementCard } from '../StageBoard';
import type { StageKanban } from '../../../types/changes';

function Where() {
  const loc = useLocation();
  return <div data-testid="location">{loc.pathname}</div>;
}

function renderBoard(data: StageKanban, onChanged = vi.fn()) {
  render(
    <ThemeProvider theme={theme}>
      <MemoryRouter initialEntries={[`/projects/${PID}/kanban`]}>
        <Routes>
          <Route
            path="*"
            element={
              <>
                <StageBoard data={data} projectId={PID} onChanged={onChanged} />
                <Where />
              </>
            }
          />
        </Routes>
      </MemoryRouter>
    </ThemeProvider>,
  );
  return { onChanged };
}

describe('StageBoard', () => {
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
  });

  it('renders the five stage columns with titles, counts and hints', () => {
    renderBoard(stageKanban());
    const keys = ['plan', 'design', 'build', 'deploy', 'maintain'];
    keys.forEach((k) => expect(screen.getByTestId(`stage-col-${k}`)).toBeInTheDocument());
    const plan = screen.getByTestId('stage-col-plan');
    expect(within(plan).getByText('计划')).toBeInTheDocument();
    expect(within(plan).getByText('2')).toBeInTheDocument();
    expect(within(plan).getByText('intent')).toBeInTheDocument();
    expect(within(screen.getByTestId('stage-col-build')).getByText('构建与测试')).toBeInTheDocument();
    expect(within(screen.getByTestId('stage-col-design')).getByText('暂无')).toBeInTheDocument();
    expect(within(screen.getByTestId('stage-col-maintain')).getByText('暂无')).toBeInTheDocument();
    const deploy = screen.getByTestId('stage-col-deploy');
    expect(within(deploy).getByText('!9 feat')).toBeInTheDocument();
    expect(within(deploy).getByText('symphony/app-3 · CI success')).toBeInTheDocument();
  });

  it('shows sub-state chips, waiting-for-approval, track and doc progress', () => {
    renderBoard(stageKanban());
    const c1 = screen.getByTestId('stage-card-1');
    expect(within(c1).getByText('待启动')).toBeInTheDocument();
    expect(within(c1).queryByText(/^等待审批/)).not.toBeInTheDocument();

    const c2 = screen.getByTestId('stage-card-2');
    expect(within(c2).getByText('待审 intent')).toBeInTheDocument();
    expect(within(c2).getByText(/^等待审批( · .+)?$/)).toBeInTheDocument();
    expect(within(c2).getByText('track:full')).toBeInTheDocument();
    // intent in_review ◐, spec/plan not created ○
    expect(within(c2).getByLabelText('文档进度').textContent).toBe('I◐S○P○');
  });

  it('marks AI drafting running and shows per-track doc progress', () => {
    const data = stageKanban();
    const tpl = data.columns[0].issues[1];
    data.columns[1].issues = [
      {
        ...tpl,
        iid: 5,
        placement: { column: 'design', subState: '起草 spec', anomaly: false, waitingHuman: false },
        flow: {
          state: 'spec',
          track: 'full',
          docsMrUrl: null,
          mergeError: null,
          documents: [
            { docType: 'intent', status: 'approved', draftState: 'idle' },
            { docType: 'spec', status: 'draft', draftState: 'running' },
          ],
        },
      },
      {
        ...tpl,
        iid: 6,
        placement: { column: 'design', subState: '起草 plan', anomaly: false, waitingHuman: false },
        flow: {
          state: 'plan',
          track: 'plan',
          docsMrUrl: null,
          mergeError: null,
          documents: [{ docType: 'plan', status: 'draft', draftState: 'failed' }],
        },
      },
    ];
    renderBoard(data);
    const c5 = screen.getByTestId('stage-card-5');
    expect(within(c5).getByText('AI 运行中')).toBeInTheDocument();
    expect(within(c5).getByLabelText('文档进度').textContent).toBe('I●S✎P○');
    expect(within(c5).queryByText('文档 MR')).not.toBeInTheDocument();
    const c6 = screen.getByTestId('stage-card-6');
    expect(within(c6).getByLabelText('文档进度').textContent).toBe('P✎');
    expect(within(c6).queryByText('AI 运行中')).not.toBeInTheDocument();
  });

  it('shows 排队中 for drafts waiting for a session slot', () => {
    const data = stageKanban();
    const tpl = data.columns[0].issues[1];
    data.columns[1].issues = [
      {
        ...tpl,
        iid: 12,
        placement: { column: 'design', subState: '起草 spec', anomaly: false, waitingHuman: false },
        flow: { ...tpl.flow!, state: 'spec', documents: [{ docType: 'spec', status: 'draft', draftState: 'queued' }] },
      },
    ];
    renderBoard(data);
    const c = screen.getByTestId('stage-card-12');
    expect(within(c).getByText('排队中')).toBeInTheDocument();
    expect(within(c).queryByText(/AI 运行中/)).not.toBeInTheDocument();
  });

  it('shows a label anomaly warning icon only on anomalous cards', () => {
    renderBoard(stageKanban());
    expect(within(screen.getByTestId('stage-card-3')).getByLabelText('label 异常')).toBeInTheDocument();
    expect(within(screen.getByTestId('stage-card-2')).queryByLabelText('label 异常')).not.toBeInTheDocument();
    expect(within(screen.getByTestId('stage-card-1')).queryByLabelText('label 异常')).not.toBeInTheDocument();
  });

  it('links to the docs MR when the flow has one', () => {
    renderBoard(stageKanban());
    const link = within(screen.getByTestId('stage-card-2')).getByRole('link', { name: '文档 MR' });
    expect(link).toHaveAttribute('href', 'http://mr');
    expect(link).toHaveAttribute('target', '_blank');
  });

  it('shows the MR load error banner', () => {
    const data = stageKanban();
    data.prError = 'GitLab 503';
    renderBoard(data);
    expect(screen.getByText('MR 加载失败：GitLab 503')).toBeInTheDocument();
  });

  it('navigates to the workbench for cards with a flow and to the issue otherwise', async () => {
    const user = userEvent.setup();
    renderBoard(stageKanban());
    await user.click(screen.getByRole('button', { name: '#2 Issue 2' }));
    expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/changes/2`);
    await user.click(screen.getByRole('button', { name: '#1 Issue 1' }));
    expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/issues/1`);
  });

  /** The document flow stays for non-GitLab projects (harness refactor §1.4). */
  const githubBoard = () => ({ ...stageKanban(), platform: 'github' });

  it('"开始文档流程" only on 待启动 cards without flow; dialog POSTs /changes and navigates', async () => {
    const user = userEvent.setup();
    const bodies: unknown[] = [];
    server.use(
      http.post(`*/api/projects/${PID}/changes`, async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json({
          success: true,
          retCode: '0',
          retMsg: 'ok',
          data: makeFlow({ flow: { ...makeFlow().flow, issueIid: 1 } }),
        });
      }),
    );
    const { onChanged } = renderBoard(githubBoard());
    expect(within(screen.getByTestId('stage-card-2')).queryByRole('button', { name: '开始文档流程' })).not.toBeInTheDocument();
    expect(within(screen.getByTestId('stage-card-3')).queryByRole('button', { name: '开始文档流程' })).not.toBeInTheDocument();

    await user.click(within(screen.getByTestId('stage-card-1')).getByRole('button', { name: '开始文档流程' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('开始文档流程 · #1')).toBeInTheDocument();
    const select = within(dialog).getByRole('combobox');
    expect(select).toHaveTextContent('track:plan（只写 plan，默认）');
    await user.click(select);
    await user.click(await screen.findByRole('option', { name: 'track:full（intent → spec → plan）' }));
    await user.click(within(dialog).getByRole('button', { name: '开始' }));

    await waitFor(() => expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/changes/1`));
    expect(bodies).toEqual([{ track: 'full', issueIid: 1 }]);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('defaults to track:plan when started without changing the select', async () => {
    const user = userEvent.setup();
    const bodies: unknown[] = [];
    server.use(
      http.post(`*/api/projects/${PID}/changes`, async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json({ success: true, retCode: '0', retMsg: 'ok', data: makeFlow() });
      }),
    );
    renderBoard(githubBoard());
    await user.click(within(screen.getByTestId('stage-card-1')).getByRole('button', { name: '开始文档流程' }));
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: '开始' }));
    await waitFor(() => expect(bodies).toEqual([{ track: 'plan', issueIid: 1 }]));
  });

  it('offers track:fast only for whitelisted labels; fast start refreshes without navigating', async () => {
    const user = userEvent.setup();
    const bodies: unknown[] = [];
    server.use(
      http.post(`*/api/projects/${PID}/changes`, async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json({ success: true, retCode: '0', retMsg: 'ok', data: { issueIid: 1, track: 'fast' } });
      }),
    );
    const data = githubBoard();
    data.fastTrackLabels = ['hotfix'];
    const { onChanged } = renderBoard(data);
    await user.click(within(screen.getByTestId('stage-card-1')).getByRole('button', { name: '开始文档流程' }));
    let dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('combobox', { name: '路径' }));
    const fast = await screen.findByRole('option', { name: /track:fast/ });
    expect(fast).toHaveAttribute('aria-disabled', 'true');
    await user.keyboard('{Escape}');
    await user.click(within(dialog).getByRole('button', { name: '取消' }));

    data.columns[0].issues[0].labels = ['Hotfix'];
    renderBoard(data, onChanged);
    const cards = screen.getAllByTestId('stage-card-1');
    await user.click(within(cards[cards.length - 1]).getByRole('button', { name: '开始文档流程' }));
    dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('combobox', { name: '路径' }));
    await user.click(await screen.findByRole('option', { name: /track:fast/ }));
    await user.click(within(dialog).getByRole('button', { name: '开始' }));
    await waitFor(() => expect(bodies).toEqual([{ track: 'fast', issueIid: 1 }]));
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(screen.getAllByTestId('location').pop()).toHaveTextContent(`/projects/${PID}/kanban`);
  });

  it('keeps the dialog open and shows the server error when start fails', async () => {
    const user = userEvent.setup();
    server.use(
      http.post(`*/api/projects/${PID}/changes`, () =>
        HttpResponse.json({ success: false, retCode: 'BIZ_003', retMsg: 'Issue 已有文档流程' }, { status: 409 }),
      ),
    );
    const { onChanged } = renderBoard(githubBoard());
    await user.click(within(screen.getByTestId('stage-card-1')).getByRole('button', { name: '开始文档流程' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: '开始' }));
    expect(await within(dialog).findByText('Issue 已有文档流程')).toBeInTheDocument();
    expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/kanban`);
    expect(onChanged).not.toHaveBeenCalled();
  });
});

describe('StageBoard requirement flow (GitLab)', () => {
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
  });

  it('opens requirement cards in the requirement detail and hides the document flow', async () => {
    const user = userEvent.setup();
    const data = stageKanban();
    data.columns[0].issues[0] = { ...data.columns[0].issues[0], flow: null, labels: ['doc:intent-review', 'track:full'] };
    renderBoard(data);
    expect(screen.queryByRole('button', { name: '开始文档流程' })).not.toBeInTheDocument();
    await user.click(within(screen.getByTestId('stage-card-1')).getByRole('button', { name: /#1/ }));
    expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/requirements/1`);
  });

  it('isRequirementCard needs GitLab, no document flow and a flow stage label', () => {
    expect(isRequirementCard({ flow: null, labels: ['Merge Review'] }, 'gitlab')).toBe(true);
    expect(isRequirementCard({ flow: null, labels: ['symphony/cancelled'] }, 'gitlab')).toBe(true);
    expect(isRequirementCard({ flow: null, labels: ['bug'] }, 'gitlab')).toBe(false);
    expect(isRequirementCard({ flow: null, labels: ['Todo'] }, 'github')).toBe(false);
  });
});

describe('StageBoard A4 details', () => {
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
  });

  it('shows AI running for implementation sessions and the Human Review wait', () => {
    const data = stageKanban();
    const tpl = data.columns[2].issues[0];
    data.columns[2].issues = [
      { ...tpl, iid: 7, placement: { column: 'build', subState: '实现中', anomaly: false, waitingHuman: false }, aiRunning: { since: new Date(Date.now() - 2 * 3600_000).toISOString(), instance: 'dev' } },
      { ...tpl, iid: 8, placement: { column: 'build', subState: '待人工审查', anomaly: false, waitingHuman: true }, humanReviewSince: new Date(Date.now() - 3 * 86400_000).toISOString() },
    ];
    renderBoard(data);
    expect(within(screen.getByTestId('stage-card-7')).getByText('AI 运行中 · 2 小时')).toBeInTheDocument();
    expect(within(screen.getByTestId('stage-card-8')).getByText('等待审批 · 3 天')).toBeInTheDocument();
    expect(within(screen.getByTestId('stage-card-8')).queryByText(/AI 运行中/)).not.toBeInTheDocument();
  });

  it('uses the anomaly reason as the warning tooltip', async () => {
    const user = userEvent.setup();
    const data = stageKanban();
    data.columns[2].issues[0].placement.anomalyReason = '文档阶段被人工改为 Todo，将按 track:fast 处理';
    renderBoard(data);
    await user.hover(within(screen.getByTestId('stage-card-3')).getByLabelText('label 异常'));
    expect(await screen.findByText('文档阶段被人工改为 Todo，将按 track:fast 处理')).toBeInTheDocument();
  });

  it('marks merge failure in red with the merge error tooltip', async () => {
    const user = userEvent.setup();
    const data = stageKanban();
    const tpl = data.columns[0].issues[1];
    data.columns[2].issues = [
      {
        ...tpl,
        iid: 11,
        placement: { column: 'build', subState: '合并失败', anomaly: false, waitingHuman: false },
        flow: { ...tpl.flow!, state: 'plan_approved_pending_merge', mergeError: '冲突' },
      },
    ];
    renderBoard(data);
    const chip = within(screen.getByTestId('stage-card-11')).getByText('合并失败');
    expect(chip.closest('.MuiChip-root')).toHaveClass('MuiChip-colorError');
    await user.hover(chip);
    expect(await screen.findByText('冲突')).toBeInTheDocument();
  });

  it('routes cards and MRs to their own project in the global board', async () => {
    const user = userEvent.setup();
    const data = stageKanban();
    data.columns[0].issues[0] = { ...data.columns[0].issues[0], projectId: 42, projectName: 'other' };
    data.columns[3].mergeRequests[0] = { ...data.columns[3].mergeRequests[0], projectId: 43, projectName: 'mrs' };
    renderBoard(data);
    expect(within(screen.getByTestId('stage-card-1')).getByText('other')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: '#1 Issue 1' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/projects/42/issues/1');
    await user.click(screen.getByRole('button', { name: '!9 feat' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/projects/43/mrs/9');
  });
});

describe('waitedFor', () => {
  it('formats durations', async () => {
    const { waitedFor } = await import('../StageBoard');
    const now = Date.parse('2026-10-27T10:00:00Z');
    expect(waitedFor('2026-10-27 09:30:00', now)).toBe('30 分钟');
    expect(waitedFor('2026-10-27T05:00:00Z', now)).toBe('5 小时');
    expect(waitedFor('2026-10-24T10:00:00Z', now)).toBe('3 天');
    expect(waitedFor('bad', now)).toBe('');
  });
});

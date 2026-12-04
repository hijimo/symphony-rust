import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { ThemeProvider } from '@mui/material/styles';
import { http } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import theme from '../../theme';
import { server } from '../../test/mocks/server';
import { ok } from '../../test/requirementFixtures';
import InboxPage from '../InboxPage';
import type { Inbox, InboxItem } from '../../types/requirements';

function Where() {
  return <div data-testid="location">{useLocation().pathname + useLocation().search}</div>;
}

const item = (iid: number, over: Partial<InboxItem>): InboxItem => ({
  projectId: 7,
  projectName: 'app',
  iid,
  title: `需求 ${iid}`,
  webUrl: '',
  kind: 'gate',
  gate: null,
  stage: null,
  since: '2026-11-20T00:00:00Z',
  overdue: false,
  canAct: true,
  message: null,
  assignees: [],
  ...over,
});

function renderPage() {
  render(
    <ThemeProvider theme={theme}>
      <MemoryRouter initialEntries={['/inbox']}>
        <Routes>
          <Route path="/inbox" element={<InboxPage />} />
          <Route path="*" element={<Where />} />
        </Routes>
      </MemoryRouter>
    </ThemeProvider>,
  );
}

describe('InboxPage', () => {
  let inbox: Inbox;
  let calls: string[];
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
    calls = [];
    inbox = {
      items: [
        item(1, { kind: 'gate', gate: 'G1', stage: 'intent_review', overdue: true }),
        item(2, { kind: 'question', stage: 'in_progress', message: '进度数据从哪个服务取？' }),
        item(3, { kind: 'failed', stage: 'plan', message: 'plan 连续失败 3 次' }),
        item(4, { kind: 'gate', gate: 'G2', stage: 'spec_review', canAct: false }),
        item(5, { kind: 'intent_draft', stage: 'intent' }),
        item(6, { kind: 'merged', message: '已合并：!7' }),
      ],
      alerts: [
        { projectId: 7, projectName: 'app', iid: null, kind: 'dispatch_paused', message: '派发已暂停：未登录', since: '' },
        { projectId: 7, projectName: 'app', iid: 9, kind: 'internal_error', message: '已暂停处理 #9', since: '' },
      ],
    };
    server.use(
      http.get('*/api/inbox', () => ok(inbox)),
      http.post('*/api/projects/7/requirements/2/answer', async ({ request }) => {
        calls.push(`answer ${JSON.stringify(await request.json())}`);
        return ok({ iid: 2, stage: 'in_progress' });
      }),
      http.post('*/api/projects/7/requirements/3/retry', () => {
        calls.push('retry 3');
        return ok({ iid: 3, stage: 'plan' });
      }),
      http.post('*/api/projects/7/resume-dispatch', () => {
        calls.push('resume');
        return ok({ resumed: true });
      }),
    );
  });

  it('lists what waits for people, pins overdue items and shows system alerts', async () => {
    renderPage();
    const g1 = await screen.findByTestId('inbox-item-1');
    expect(within(g1).getByLabelText('已超时')).toBeInTheDocument();
    expect(within(g1).getByText('G1 待审批')).toBeInTheDocument();
    expect(screen.getByTestId('inbox-item-2')).toHaveTextContent('进度数据从哪个服务取？');
    expect(screen.getByTestId('inbox-item-4')).toHaveTextContent('你不是这一关的审批人');
    expect(screen.getByText('最近合并')).toBeInTheDocument();
    expect(screen.getByText(/派发已暂停：未登录/)).toBeInTheDocument();
    expect(screen.getByText('app #9 · Symphony 内部错误')).toBeInTheDocument();
  });

  it('answers questions, retries failures and resumes dispatch in place', async () => {
    renderPage();
    const q = await screen.findByTestId('inbox-item-2');
    await userEvent.type(within(q).getByPlaceholderText('直接回答'), '从 claims 服务取');
    await userEvent.click(within(q).getByRole('button', { name: '回答' }));
    await userEvent.click(within(screen.getByTestId('inbox-item-3')).getByRole('button', { name: '重试' }));
    await userEvent.click(screen.getByRole('button', { name: '恢复派发' }));
    await waitFor(() => expect(calls).toEqual(['answer {"answer":"从 claims 服务取"}', 'retry 3', 'resume']));
  });

  it('opens the requirement or the conversation for drafts', async () => {
    renderPage();
    await userEvent.click(within(await screen.findByTestId('inbox-item-5')).getByRole('button', { name: '继续修改' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/projects/7/requirements/new?iid=5');
  });
});

import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { ThemeProvider } from '@mui/material/styles';
import { http } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import theme from '../../theme';
import { server } from '../../test/mocks/server';
import { INTENT, PID, fail, makeDetail, ok } from '../../test/requirementFixtures';
import NewRequirementPage, { SIMILAR_DEBOUNCE_MS, similarityText } from '../projects/NewRequirementPage';
import type { NewContext } from '../../types/requirements';

const base = `*/api/projects/${PID}/requirements`;
const FEATURE = '## 背景\n\n## 目标\n\n## 验收标准\n- [ ] \n';
const BUG = '## 现象\n\n## 复现步骤\n';

function Where() {
  return <div data-testid="location">{useLocation().pathname}</div>;
}

function renderPage(path = `/projects/${PID}/requirements/new`) {
  render(
    <ThemeProvider theme={theme}>
      <MemoryRouter initialEntries={[path]}>
        <Routes>
          <Route path="/projects/:id/requirements/new" element={<NewRequirementPage />} />
          <Route path="*" element={<Where />} />
        </Routes>
      </MemoryRouter>
    </ThemeProvider>,
  );
}

const context = (over: Partial<NewContext> = {}): NewContext => ({
  architecture: { present: true, path: 'docs/architecture.md', blobId: 'b1', documents: ['docs/architecture.md'] },
  milestones: [{ id: 500, iid: 1, title: '2026 Q4', state: 'active', dueDate: null }],
  templates: { feature: FEATURE, bug: BUG },
  canChoosePlanTrack: true,
  aiAvailable: true,
  ...over,
});

describe('similarityText', () => {
  it('uses the title and the goal or symptom', () => {
    expect(similarityText({ title: '门户进度', description: '## 背景\nx\n## 目标\n<!-- 提示 -->\n看到进度\n## 验收标准\n- [ ] y' })).toBe('门户进度 看到进度');
    expect(similarityText({ title: '', description: '## 现象\n500 错误' })).toBe('500 错误');
  });
});

describe('NewRequirementPage', () => {
  let calls: { path: string; body: unknown }[];
  let similarQueries: string[];
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
    calls = [];
    similarQueries = [];
    server.use(
      http.get(`${base}/new/context`, () => ok(context())),
      http.get(`${base}/new/similar`, ({ request }) => {
        similarQueries.push(new URL(request.url).searchParams.get('q') ?? '');
        return ok([{ iid: 3, title: '理赔进度推送', state: 'opened', stage: 'todo', webUrl: 'http://g/3', score: 0.43 }]);
      }),
      http.post(`${base}/new/chat`, async ({ request }) => {
        const body = await request.json();
        calls.push({ path: 'chat', body });
        return ok({ reply: '还需要补充证据吗？', draft: { kind: 'feature', title: '门户显示理赔进度', description: INTENT }, tools: ['update_draft'] });
      }),
      http.post(`${base}/new/upload`, ({ request }) => {
        calls.push({ path: 'upload', body: new URL(request.url).searchParams.get('filename') });
        return ok({ markdown: '![screen.png](/uploads/a/screen.png)', url: '/uploads/a/screen.png', filename: 'screen.png' });
      }),
      http.post(base, async ({ request }) => {
        calls.push({ path: 'submit', body: await request.json() });
        return ok({ iid: 55, webUrl: '', stage: 'intent_review' });
      }),
    );
  });
  afterEach(() => vi.useRealTimers());

  it('fills the draft from the conversation and submits it to G1', async () => {
    renderPage();
    const input = await screen.findByPlaceholderText(/描述需求/);
    await userEvent.type(input, '门户上要能看到理赔进度{Enter}');
    expect(await screen.findByText('还需要补充证据吗？')).toBeInTheDocument();
    expect(calls[0]).toEqual({
      path: 'chat',
      body: { messages: [{ role: 'user', content: '门户上要能看到理赔进度' }], draft: { kind: 'feature', title: '', description: FEATURE } },
    });
    expect(screen.getByLabelText('标题')).toHaveValue('门户显示理赔进度');
    expect(screen.getByText('门户上能看到理赔进度。')).toBeInTheDocument();

    await userEvent.click(screen.getByLabelText('路径'));
    await userEvent.click(await screen.findByRole('option', { name: '从 Plan 开始' }));
    await userEvent.click(screen.getByLabelText('里程碑'));
    await userEvent.click(await screen.findByRole('option', { name: '2026 Q4' }));
    await userEvent.type(screen.getByLabelText(/依赖的 issue/), '#12, 15');
    await userEvent.click(screen.getByRole('button', { name: '提交（从 Plan 开始）' }));
    await waitFor(() => expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/requirements/55`));
    expect(calls.find((c) => c.path === 'submit')?.body).toEqual({
      kind: 'feature',
      title: '门户显示理赔进度',
      description: INTENT,
      track: 'plan',
      milestoneId: 500,
      assignee: null,
      dependsOn: [12, 15],
    });
  });

  it('switches untouched templates with the kind and shows submit errors', async () => {
    server.use(http.post(base, () => fail(400, '缺少章节「目标」')));
    renderPage();
    await userEvent.click(await screen.findByRole('button', { name: '缺陷' }));
    await userEvent.click(screen.getByRole('tab', { name: '编辑' }));
    expect(screen.getByLabelText('正文')).toHaveValue(BUG);
    await userEvent.type(screen.getByLabelText('标题'), '导出失败');
    await userEvent.click(screen.getByRole('button', { name: '提交 G1 审批' }));
    expect(await screen.findByText('缺少章节「目标」')).toBeInTheDocument();
  });

  it('searches similar issues two seconds after the draft changes', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderPage();
    const title = await screen.findByLabelText('标题');
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    await user.type(title, '理赔进度');
    expect(similarQueries).toEqual([]);
    await act(async () => {
      vi.advanceTimersByTime(SIMILAR_DEBOUNCE_MS + 10);
    });
    await waitFor(() => expect(similarQueries).toEqual(['理赔进度']));
    expect(await screen.findByTestId('similar')).toHaveTextContent('理赔进度推送');
  });

  it('uploads attachments into the description', async () => {
    renderPage();
    const file = new File([new Uint8Array([1, 2, 3])], 'screen.png', { type: 'image/png' });
    await userEvent.upload(await screen.findByTestId('file-input'), file);
    await waitFor(() => expect(calls.find((c) => c.path === 'upload')?.body).toBe('screen.png'));
    await userEvent.click(screen.getByRole('tab', { name: '编辑' }));
    expect((screen.getByLabelText('正文') as HTMLTextAreaElement).value).toContain('![screen.png](/uploads/a/screen.png)');
  });

  it('continues a requirement sent back to Intent and resubmits it', async () => {
    server.use(
      http.get(`${base}/42`, () => ok(makeDetail({ stage: 'intent', title: '旧标题' }))),
      http.post(`${base}/42/resubmit`, async ({ request }) => {
        calls.push({ path: 'resubmit', body: await request.json() });
        return ok({ iid: 42, stage: 'intent_review' });
      }),
    );
    renderPage(`/projects/${PID}/requirements/new?iid=42`);
    expect(await screen.findByText('修改需求 #42')).toBeInTheDocument();
    await waitFor(() => expect(screen.getByLabelText('标题')).toHaveValue('旧标题'));
    expect(screen.queryByLabelText('路径')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '重新提交审批' }));
    await waitFor(() => expect(screen.getByTestId('location')).toHaveTextContent(`/projects/${PID}/requirements/42`));
    expect(calls.find((c) => c.path === 'resubmit')?.body).toEqual({ title: '旧标题', description: INTENT, kind: 'feature' });
  });
});

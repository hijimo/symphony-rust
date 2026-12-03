import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ThemeProvider } from '@mui/material/styles';
import { http } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import theme from '../../../theme';
import { server } from '../../../test/mocks/server';
import { fail, ok } from '../../../test/requirementFixtures';
import HarnessSettingsEditor, { parseMcp } from '../HarnessSettingsEditor';
import type { HarnessSettings } from '../../../types/requirements';

const PID = 3;

function renderEditor(canEdit = true) {
  render(
    <ThemeProvider theme={theme}>
      <HarnessSettingsEditor projectId={PID} canEdit={canEdit} />
    </ThemeProvider>,
  );
}

describe('parseMcp', () => {
  it('accepts a JSON array of objects', () => {
    expect(parseMcp('')).toEqual([]);
    expect(parseMcp('[{"name": "a", "command": "x"}]')).toEqual([{ name: 'a', command: 'x' }]);
    expect(() => parseMcp('{"name": "a"}')).toThrow(/JSON 数组/);
    expect(() => parseMcp('[1]')).toThrow();
  });
});

describe('HarnessSettingsEditor', () => {
  let settings: HarnessSettings;
  let puts: unknown[];
  beforeEach(() => {
    localStorage.setItem('token', 'mock-token');
    localStorage.setItem('expiresAt', '2099-01-01T00:00:00Z');
    puts = [];
    settings = {
      mcpServers: [],
      verifyCommand: null,
      protectedPaths: [],
      maxToolRuntimeMs: null,
      hasHarnessToken: false,
      harnessUser: null,
      sameIdentity: true,
    };
    server.use(
      http.get(`*/api/projects/${PID}/harness-settings`, () => ok(settings)),
      http.put(`*/api/projects/${PID}/harness-settings`, async ({ request }) => {
        const body = (await request.json()) as Record<string, unknown>;
        puts.push(body);
        if (body.harnessToken === 'maint') return fail(400, 'harness token 的账户 m 在项目中的角色（40）高于 Developer');
        settings = {
          ...settings,
          verifyCommand: (body.verifyCommand as string) || null,
          protectedPaths: body.protectedPaths as string[],
          maxToolRuntimeMs: (body.maxToolRuntimeMs as number) || null,
          ...(body.harnessToken ? { hasHarnessToken: true, harnessUser: 'dev-bot', sameIdentity: false } : {}),
          ...(body.harnessToken === '' ? { hasHarnessToken: false, harnessUser: null, sameIdentity: true } : {}),
        };
        return ok(settings);
      }),
    );
  });

  it('warns about the shared identity and saves the settings', async () => {
    renderEditor();
    expect(await screen.findByTestId('same-identity')).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText('验证命令'), 'make verify');
    await userEvent.type(screen.getByLabelText('追加的受保护路径'), 'scripts/verify.sh{Enter}codecov.yml');
    await userEvent.type(screen.getByLabelText('单条终端命令上限（分钟）'), '120');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    expect(await screen.findByText('已保存，重启服务后生效。')).toBeInTheDocument();
    expect(puts[0]).toEqual({
      mcpServers: [],
      verifyCommand: 'make verify',
      protectedPaths: ['scripts/verify.sh', 'codecov.yml'],
      maxToolRuntimeMs: 7_200_000,
    });
  });

  it('rejects invalid MCP JSON before saving and reports token role errors', async () => {
    renderEditor();
    await userEvent.type(await screen.findByLabelText('MCP 服务器（JSON）'), '{{"name": "x"}');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    expect(await screen.findByText(/JSON 数组/)).toBeInTheDocument();
    expect(puts).toHaveLength(0);

    await userEvent.clear(screen.getByLabelText('MCP 服务器（JSON）'));
    await userEvent.type(screen.getByLabelText('token'), 'maint');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    expect(await screen.findByText(/高于 Developer/)).toBeInTheDocument();

    await userEvent.clear(screen.getByLabelText('token'));
    await userEvent.type(screen.getByLabelText('token'), 'dev');
    await userEvent.click(screen.getByRole('button', { name: '保存' }));
    expect(await screen.findByText(/dev-bot/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: '移除 token' }));
    await waitFor(() => expect(puts[puts.length - 1]).toMatchObject({ harnessToken: '' }));
  });

  it('is read-only for members', async () => {
    renderEditor(false);
    expect(await screen.findByLabelText('验证命令')).toBeDisabled();
    expect(screen.queryByRole('button', { name: '保存' })).not.toBeInTheDocument();
  });
});

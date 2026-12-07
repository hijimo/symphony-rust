import { useCallback, useEffect, useState } from 'react';
import { Alert, Box, Button, CircularProgress, TextField, Typography } from '@mui/material';
import { getHarnessSettings, putHarnessSettings } from '../../api/requirements';
import type { HarnessSettings, HarnessSettingsUpdate } from '../../types/requirements';

/** Parse the MCP editor text: a JSON array of ACP `McpServer` objects. */
export function parseMcp(text: string): Record<string, unknown>[] {
  const t = text.trim();
  if (!t) return [];
  const v: unknown = JSON.parse(t);
  if (!Array.isArray(v) || v.some((x) => typeof x !== 'object' || x === null || Array.isArray(x))) {
    throw new Error('MCP 服务器需要是 JSON 数组，每项是一个对象');
  }
  return v as Record<string, unknown>[];
}

/**
 * Requirement-flow settings of a project (design §5.1, §6.1, §6.2):
 * project MCP servers, verification command, extra protected paths, the
 * terminal command limit and an optional Developer harness token.
 */
export default function HarnessSettingsEditor({ projectId, canEdit }: { projectId: number; canEdit: boolean }) {
  const [settings, setSettings] = useState<HarnessSettings | null>(null);
  const [mcp, setMcp] = useState('');
  const [verify, setVerify] = useState('');
  const [paths, setPaths] = useState('');
  const [minutes, setMinutes] = useState('');
  const [token, setToken] = useState('');
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);

  const apply = (s: HarnessSettings) => {
    setSettings(s);
    setMcp(s.mcpServers.length ? JSON.stringify(s.mcpServers, null, 2) : '');
    setVerify(s.verifyCommand ?? '');
    setPaths(s.protectedPaths.join('\n'));
    setMinutes(s.maxToolRuntimeMs ? String(Math.round(s.maxToolRuntimeMs / 60000)) : '');
  };

  const load = useCallback(async () => {
    try {
      apply(await getHarnessSettings(projectId));
    } catch (e) {
      setError((e as Error).message);
    }
  }, [projectId]);

  useEffect(() => {
    void load();
  }, [load]);

  const save = async (extra: HarnessSettingsUpdate = {}) => {
    setBusy(true);
    setError('');
    setSaved(false);
    try {
      const body: HarnessSettingsUpdate = {
        mcpServers: parseMcp(mcp),
        verifyCommand: verify,
        protectedPaths: paths.split('\n').map((p) => p.trim()).filter(Boolean),
        maxToolRuntimeMs: minutes.trim() ? Math.round(Number(minutes) * 60000) : 0,
        ...extra,
      };
      if (token.trim() && extra.harnessToken === undefined) body.harnessToken = token.trim();
      apply(await putHarnessSettings(projectId, body));
      setToken('');
      setSaved(true);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  if (!settings) return error ? <Alert severity="error">{error}</Alert> : <CircularProgress size={24} />;

  return (
    <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2, maxWidth: 760 }}>
      {error && <Alert severity="error">{error}</Alert>}
      {saved && <Alert severity="success">已保存，重启服务后生效。</Alert>}
      {settings.sameIdentity ? (
        <Alert severity="warning" data-testid="same-identity">
          agent 与合并器使用同一身份（项目 owner 的 token）。配置一个 Developer 角色的 harness token 后，agent 无法绕过合并器直接合并到默认分支。
        </Alert>
      ) : (
        <Alert severity="success">agent 使用 harness token 账户 {settings.harnessUser}（Developer）。</Alert>
      )}
      <TextField
        label="验证命令"
        helperText="项目的标准验证入口，没有 AGENTS.md 时写入兜底规则（verify.command）"
        value={verify}
        disabled={!canEdit}
        onChange={(e) => setVerify(e.target.value)}
      />
      <TextField
        label="追加的受保护路径"
        helperText="每行一个，例如验证入口文件、覆盖率配置；改动这些路径的最终 MR 需要 Maintainer 确认"
        multiline
        minRows={3}
        value={paths}
        disabled={!canEdit}
        onChange={(e) => setPaths(e.target.value)}
      />
      <TextField
        label="单条终端命令上限（分钟）"
        helperText="默认 240 分钟；留空使用默认值"
        value={minutes}
        disabled={!canEdit}
        onChange={(e) => setMinutes(e.target.value.replace(/[^0-9]/g, ''))}
      />
      <TextField
        label="MCP 服务器（JSON）"
        helperText='例如 [{"name": "docs", "command": "docs-mcp", "args": [], "env": []}]，session/new 时传给 kiro-cli'
        multiline
        minRows={4}
        value={mcp}
        disabled={!canEdit}
        onChange={(e) => setMcp(e.target.value)}
        inputProps={{ style: { fontFamily: 'monospace', fontSize: 12 } }}
      />
      <Box>
        <Typography variant="subtitle2">harness token</Typography>
        <Typography variant="body2" color="text.secondary" sx={{ mb: 1 }}>
          账户必须是项目的 Developer。保存时会检查角色，token 加密保存，不会再显示。
        </Typography>
        <Box sx={{ display: 'flex', gap: 1 }}>
          <TextField
            size="small"
            type="password"
            label={settings.hasHarnessToken ? '替换 token' : 'token'}
            value={token}
            disabled={!canEdit}
            onChange={(e) => setToken(e.target.value)}
            sx={{ flex: 1 }}
          />
          {settings.hasHarnessToken && canEdit && (
            <Button color="error" disabled={busy} onClick={() => void save({ harnessToken: '' })}>
              移除 token
            </Button>
          )}
        </Box>
      </Box>
      {canEdit && (
        <Box>
          <Button variant="contained" disabled={busy} onClick={() => void save()}>
            保存
          </Button>
        </Box>
      )}
    </Box>
  );
}

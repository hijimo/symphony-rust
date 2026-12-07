import { useCallback, useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Alert, Box, Button, Chip, CircularProgress, Paper, TextField, Typography } from '@mui/material';
import PushPinIcon from '@mui/icons-material/PushPin';
import { answerQuestion, getInbox, resumeDispatch, retryRequirement } from '../api/requirements';
import { INBOX_KIND_LABEL, STAGE_LABEL, formatTime } from '../components/requirements/common';
import type { Inbox, InboxItem } from '../types/requirements';

const ALERT_LABEL: Record<string, string> = {
  login_lost: 'kiro-cli 登录失效',
  dispatch_paused: '派发已暂停',
  approvals_unavailable: '读不到审批记录',
  branch_protection: '分支保护不满足',
  label_conflict: '多个状态 label',
  approval_mismatch: '审批与内容不一致',
  gitlab_unavailable: 'GitLab 不可用',
  internal_error: 'Symphony 内部错误',
};

function ItemCard({ item, onChanged }: { item: InboxItem; onChanged: () => void }) {
  const navigate = useNavigate();
  const [answer, setAnswer] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const detail = `/projects/${item.projectId}/requirements/${item.iid}`;

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError('');
    try {
      await fn();
      onChanged();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Paper variant="outlined" sx={{ p: 1.5, display: 'flex', flexDirection: 'column', gap: 0.75 }} data-testid={`inbox-item-${item.iid}`}>
      <Box sx={{ display: 'flex', alignItems: 'center', gap: 1, flexWrap: 'wrap' }}>
        {item.overdue && <PushPinIcon sx={{ fontSize: 16, color: '#ba1a1a' }} aria-label="已超时" />}
        <Chip size="small" color={item.kind === 'failed' ? 'error' : item.kind === 'merged' ? 'success' : 'warning'} label={item.gate ? `${item.gate} ${INBOX_KIND_LABEL[item.kind]}` : INBOX_KIND_LABEL[item.kind]} />
        <Typography sx={{ fontWeight: 600, fontSize: 14 }}>
          {item.projectName} #{item.iid} {item.title}
        </Typography>
        {item.stage && item.kind !== 'gate' && (
          <Typography sx={{ fontSize: 12, color: '#737686' }}>{STAGE_LABEL[item.stage]}</Typography>
        )}
        <Typography sx={{ fontSize: 12, color: '#737686' }}>自 {formatTime(item.since)}</Typography>
      </Box>
      {item.message && (
        <Typography variant="body2" sx={{ whiteSpace: 'pre-wrap', color: '#434655' }}>
          {item.message}
        </Typography>
      )}
      {error && <Alert severity="error">{error}</Alert>}
      {item.kind === 'question' && (
        <Box sx={{ display: 'flex', gap: 1 }}>
          <TextField size="small" fullWidth placeholder="直接回答" value={answer} onChange={(e) => setAnswer(e.target.value)} />
          <Button
            variant="contained"
            size="small"
            disabled={busy || !answer.trim()}
            onClick={() => run(() => answerQuestion(item.projectId, item.iid, answer.trim()))}
          >
            回答
          </Button>
        </Box>
      )}
      <Box sx={{ display: 'flex', gap: 1 }}>
        {item.kind === 'failed' && (
          <Button size="small" variant="outlined" disabled={busy} onClick={() => run(() => retryRequirement(item.projectId, item.iid))}>
            重试
          </Button>
        )}
        {item.kind === 'intent_draft' ? (
          <Button size="small" onClick={() => navigate(`/projects/${item.projectId}/requirements/new?iid=${item.iid}`)}>
            继续修改
          </Button>
        ) : (
          <Button size="small" onClick={() => navigate(detail)}>
            {item.kind === 'merged' ? '查看' : item.canAct ? '去处理' : '查看'}
          </Button>
        )}
        {!item.canAct && item.kind !== 'merged' && (
          <Typography sx={{ fontSize: 12, color: '#737686', alignSelf: 'center' }}>你不是这一关的审批人</Typography>
        )}
      </Box>
    </Paper>
  );
}

/** Everything waiting for people across the user's GitLab projects (design §4.1). */
export default function InboxPage() {
  const [inbox, setInbox] = useState<Inbox | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      setInbox(await getInbox());
      setError('');
    } catch (e) {
      setError((e as Error).message);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (!inbox) return error ? <Alert severity="error">{error}</Alert> : <CircularProgress />;

  const todo = inbox.items.filter((i) => i.kind !== 'merged');
  const merged = inbox.items.filter((i) => i.kind === 'merged');

  return (
    <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2, maxWidth: 1000 }}>
      <Typography variant="h6" sx={{ fontWeight: 600 }}>收件箱</Typography>
      {error && <Alert severity="error">{error}</Alert>}
      {inbox.alerts.map((a, i) => (
        <Alert
          key={`${a.projectId}-${a.kind}-${a.iid ?? ''}-${i}`}
          severity={a.iid ? 'warning' : 'error'}
          action={
            a.kind === 'dispatch_paused' ? (
              <Button
                size="small"
                disabled={busy}
                onClick={async () => {
                  setBusy(true);
                  try {
                    await resumeDispatch(a.projectId);
                    await load();
                  } catch (e) {
                    setError((e as Error).message);
                  } finally {
                    setBusy(false);
                  }
                }}
              >
                恢复派发
              </Button>
            ) : undefined
          }
        >
          <strong>{a.projectName}{a.iid ? ` #${a.iid}` : ''} · {ALERT_LABEL[a.kind] ?? a.kind}</strong>：{a.message}
        </Alert>
      ))}
      {todo.length === 0 && inbox.alerts.length === 0 && (
        <Typography color="text.secondary">没有需要处理的事。</Typography>
      )}
      {todo.map((item) => (
        <ItemCard key={`${item.projectId}-${item.iid}-${item.kind}`} item={item} onChanged={() => void load()} />
      ))}
      {merged.length > 0 && (
        <>
          <Typography variant="subtitle1" sx={{ fontWeight: 600, mt: 1 }}>最近合并</Typography>
          {merged.map((item) => (
            <ItemCard key={`${item.projectId}-${item.iid}-merged`} item={item} onChanged={() => void load()} />
          ))}
        </>
      )}
    </Box>
  );
}

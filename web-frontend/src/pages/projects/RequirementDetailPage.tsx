import { useCallback, useEffect, useRef, useState } from 'react';
import { useNavigate, useParams } from 'react-router-dom';
import {
  Accordion,
  AccordionDetails,
  AccordionSummary,
  Alert,
  Box,
  Button,
  Chip,
  CircularProgress,
  Link,
  Paper,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableRow,
  TextField,
  Typography,
} from '@mui/material';
import ExpandMoreIcon from '@mui/icons-material/ExpandMore';
import MarkdownPreview from '../../components/workbench/MarkdownPreview';
import ApprovalPanel from '../../components/requirements/ApprovalPanel';
import { DEVELOPMENT, StageChip, TextDialog, formatTime } from '../../components/requirements/common';
import {
  answerQuestion,
  cancelRequirement,
  deleteIntegrationBranch,
  getRequirement,
  getReview,
  mergeConfirm,
  mergeSendBack,
  refreshAdmission,
  retryRequirement,
  sendBack,
} from '../../api/requirements';
import type { RequirementDetail, Review } from '../../types/requirements';

type Pending = null | 'cancel' | 'back-spec' | 'back-plan' | 'merge-back';

const TRACK_LABEL: Record<string, string> = { full: '完整流程', plan: '从 Plan 开始', fast: '快速通道' };

function Section({ title, children, defaultExpanded = true }: { title: string; children: React.ReactNode; defaultExpanded?: boolean }) {
  return (
    <Accordion defaultExpanded={defaultExpanded} disableGutters variant="outlined">
      <AccordionSummary expandIcon={<ExpandMoreIcon />}>
        <Typography sx={{ fontWeight: 600 }}>{title}</Typography>
      </AccordionSummary>
      <AccordionDetails>{children}</AccordionDetails>
    </Accordion>
  );
}

/** Requirement detail (design §4.1): state, Tasks, MRs, branch, runs, approvals; send back and cancel. */
export default function RequirementDetailPage() {
  const params = useParams<{ id: string; iid: string }>();
  const projectId = Number(params.id);
  const iid = Number(params.iid);
  const navigate = useNavigate();
  const [detail, setDetail] = useState<RequirementDetail | null>(null);
  const [review, setReview] = useState<Review | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<Pending>(null);
  const [answer, setAnswer] = useState('');
  const admissionAsked = useRef(false);

  const load = useCallback(async () => {
    try {
      const [d, r] = await Promise.all([getRequirement(projectId, iid), getReview(projectId, iid)]);
      setDetail(d);
      setReview(r);
      setError('');
    } catch (e) {
      setError((e as Error).message);
    }
  }, [projectId, iid]);

  useEffect(() => {
    void load();
  }, [load]);

  // Opening the G1 page re-checks similar issues and regenerates the
  // admission check (design §4.2); the page works without it.
  useEffect(() => {
    if (detail?.stage !== 'intent_review' || admissionAsked.current) return;
    admissionAsked.current = true;
    refreshAdmission(projectId, iid)
      .then(() => getReview(projectId, iid).then(setReview))
      .catch(() => undefined);
  }, [detail?.stage, projectId, iid]);

  const run = async (fn: () => Promise<unknown>, done?: string) => {
    setBusy(true);
    setError('');
    try {
      await fn();
      setPending(null);
      if (done) setNotice(done);
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  if (!detail) {
    return error ? <Alert severity="error">{error}</Alert> : <CircularProgress />;
  }

  const open = detail.state !== 'closed';
  const development = detail.stage !== null && DEVELOPMENT.includes(detail.stage);
  const finalMrs = detail.mergeRequests.filter((m) => m.final && m.state === 'opened');
  const question = detail.blocked && review && !review.approvalBlocked;
  // The merger blocked the issue (e.g. no runner); its comment says why.
  const mergeBlocked = detail.stage === 'merging' && !!detail.mergeCheck;

  return (
    <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2, maxWidth: 1100 }}>
      <Box>
        <Link component="button" onClick={() => navigate(`/projects/${projectId}/kanban`)} sx={{ fontSize: 13 }}>
          ← 返回看板
        </Link>
        <Box sx={{ display: 'flex', alignItems: 'center', gap: 1, mt: 1, flexWrap: 'wrap' }}>
          <Typography variant="h6" sx={{ fontWeight: 600 }}>
            #{detail.iid} {detail.title}
          </Typography>
          {open && <StageChip stage={detail.stage} blocked={detail.blocked} failed={detail.failed} />}
          {detail.cancelled && <Chip size="small" label="已取消" />}
          {!open && !detail.cancelled && <Chip size="small" color="success" label="已完成" />}
          <Chip size="small" variant="outlined" label={TRACK_LABEL[detail.track] ?? detail.track} />
          <Chip size="small" variant="outlined" label={detail.kind === 'bug' ? '缺陷' : '需求'} />
          <Link href={detail.webUrl} target="_blank" rel="noreferrer" sx={{ fontSize: 13 }}>
            在 GitLab 中查看
          </Link>
        </Box>
        <Typography variant="body2" color="text.secondary">
          {detail.author && `提出人 ${detail.author} · `}
          {detail.assignees.length > 0 && `负责人 ${detail.assignees.join('、')} · `}
          {detail.milestone && `里程碑 ${detail.milestone.title} · `}
          更新于 {formatTime(detail.updatedAt)}
        </Typography>
      </Box>

      {error && <Alert severity="error">{error}</Alert>}
      {notice && <Alert severity="success" onClose={() => setNotice('')}>{notice}</Alert>}
      {detail.alerts.map((a) => (
        <Alert key={a.kind} severity="warning">{a.message}</Alert>
      ))}

      {review && <ApprovalPanel projectId={projectId} review={review} onDone={() => void load()} />}

      {detail.stage === 'intent' && open && (
        <Alert
          severity="info"
          action={
            <Button size="small" onClick={() => navigate(`/projects/${projectId}/requirements/new?iid=${iid}`)}>
              继续修改
            </Button>
          }
        >
          需求在 Intent 状态：按审批意见修改后重新提交。
        </Alert>
      )}

      {question && (
        <Paper variant="outlined" sx={{ p: 2 }}>
          <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>
            {mergeBlocked ? '合并器在等人处理' : 'agent 在等待回答'}
          </Typography>
          {mergeBlocked ? (
            <Box sx={{ bgcolor: '#f3f3fe', borderRadius: 1, mb: 1 }}>
              <MarkdownPreview content={detail.mergeCheck ?? ''} />
            </Box>
          ) : (
            <Typography variant="body2" color="text.secondary" sx={{ mb: 1 }}>
              问题见 issue 最新的评论。回答会以评论写入 issue（注明回答人），然后去掉 symphony/blocked。
            </Typography>
          )}
          <TextField fullWidth multiline minRows={3} label="回答" value={answer} onChange={(e) => setAnswer(e.target.value)} />
          <Button
            sx={{ mt: 1 }}
            variant="contained"
            disabled={busy || !answer.trim()}
            onClick={() => run(() => answerQuestion(projectId, iid, answer.trim()).then(() => setAnswer('')), '已回答')}
          >
            提交回答
          </Button>
        </Paper>
      )}

      {detail.failed && open && (
        <Alert
          severity="error"
          action={
            <Button size="small" disabled={busy} onClick={() => run(() => retryRequirement(projectId, iid), '已重试，失败计数清零')}>
              重试
            </Button>
          }
        >
          同一阶段连续失败，Symphony 已停止派发。可以重试，也可以退回或取消。
        </Alert>
      )}

      {detail.stage === 'merge_review' && open && (
        <Paper variant="outlined" sx={{ p: 2 }} data-testid="merge-review">
          <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>待确认合并</Typography>
          <Typography variant="body2" color="text.secondary" sx={{ mb: 1 }}>
            最终 MR 触及受保护路径（AGENTS.md、.kiro/、CI 配置等），需要项目 Maintainer 确认。确认只对当前提交有效。
          </Typography>
          {finalMrs.map((m) => (
            <Typography key={m.iid} variant="body2">
              <Link href={m.webUrl} target="_blank" rel="noreferrer">!{m.iid} {m.title}</Link>
              {m.sha && <code style={{ marginLeft: 8 }}>{m.sha.slice(0, 12)}</code>}
              <Link href={`${m.webUrl}/diffs`} target="_blank" rel="noreferrer" sx={{ ml: 1 }}>查看 diff</Link>
            </Typography>
          ))}
          {detail.mergeCheck && (
            <Box sx={{ bgcolor: '#f3f3fe', borderRadius: 1, mt: 1 }}>
              <MarkdownPreview content={detail.mergeCheck} />
            </Box>
          )}
          <Box sx={{ display: 'flex', gap: 1, mt: 1 }}>
            <Button
              variant="contained"
              disabled={busy || finalMrs.length === 0}
              onClick={() => run(() => mergeConfirm(projectId, iid, finalMrs.map((m) => m.sha ?? '')), '已确认，交给合并器')}
            >
              确认合并
            </Button>
            <Button variant="outlined" disabled={busy} onClick={() => setPending('merge-back')}>
              退回开发
            </Button>
          </Box>
        </Paper>
      )}

      {open && (
        <Box sx={{ display: 'flex', gap: 1 }}>
          {development && (
            <>
              <Button variant="outlined" disabled={busy} onClick={() => setPending('back-spec')}>退回到 Spec</Button>
              <Button variant="outlined" disabled={busy} onClick={() => setPending('back-plan')}>退回到 Plan</Button>
            </>
          )}
          <Button variant="outlined" color="error" disabled={busy} onClick={() => setPending('cancel')}>取消需求</Button>
        </Box>
      )}
      {detail.cancelled && detail.integrationBranch?.exists && (
        <Alert
          severity="info"
          action={
            <Button
              size="small"
              color="error"
              disabled={busy}
              onClick={() => {
                if (window.confirm(`删除集成分支 ${detail.integrationBranch?.name}？`)) {
                  void run(() => deleteIntegrationBranch(projectId, iid), '集成分支已删除');
                }
              }}
            >
              删除集成分支
            </Button>
          }
        >
          集成分支 {detail.integrationBranch.name} 已保留。
        </Alert>
      )}

      {detail.currentRun && (
        <Paper variant="outlined" sx={{ p: 2 }} data-testid="current-run">
          <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>当前运行</Typography>
          <Typography variant="body2">
            开始 {formatTime(detail.currentRun.startedAt)} · 最近活动 {formatTime(detail.currentRun.lastEventAt)} · credit{' '}
            {detail.currentRun.creditUsed.toFixed(2)}
          </Typography>
          {detail.currentRun.currentCommand && (
            <Typography variant="body2">
              正在执行：<code>{detail.currentRun.currentCommand}</code>
            </Typography>
          )}
          {detail.currentRun.lastMessage && (
            <Typography variant="body2" color="text.secondary">{detail.currentRun.lastMessage}</Typography>
          )}
        </Paper>
      )}

      <Section title={`子 Task（${detail.tasks.length}）`}>
        {detail.tasks.length === 0 ? (
          <Typography variant="body2" color="text.secondary">还没有子 Task。</Typography>
        ) : (
          detail.tasks.map((t) => (
            <Box key={t.iid} sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
              <Chip size="small" label={t.closed ? '已关闭' : t.labels.find((l) => l.startsWith('status/')) ?? '打开'} />
              {t.webUrl ? <Link href={t.webUrl} target="_blank" rel="noreferrer">#{t.iid}</Link> : `#${t.iid}`}
              <Typography variant="body2">{t.title}</Typography>
            </Box>
          ))
        )}
      </Section>

      <Section title="分支与 MR">
        {detail.integrationBranch ? (
          <Typography variant="body2" data-testid="integration-branch">
            集成分支 <code>{detail.integrationBranch.name}</code>
            {detail.integrationBranch.behindBy !== null && ` · 落后 ${detail.defaultBranch} ${detail.integrationBranch.behindBy} 个提交`}
            {!detail.integrationBranch.exists && '（已删除）'}
          </Typography>
        ) : (
          <Typography variant="body2" color="text.secondary">没有登记集成分支。</Typography>
        )}
        {detail.mergeRequests.map((m) => (
          <Typography key={m.iid} variant="body2">
            <Link href={m.webUrl} target="_blank" rel="noreferrer">!{m.iid}</Link> {m.title} · {m.sourceBranch} → {m.targetBranch} · {m.state}
            {m.final && <Chip size="small" label="最终 MR" sx={{ ml: 1, height: 18 }} />}
          </Typography>
        ))}
      </Section>

      <Section title="需求描述">
        <MarkdownPreview content={detail.description || '（没有描述）'} />
      </Section>
      {detail.spec && (
        <Section title="spec" defaultExpanded={false}>
          <MarkdownPreview content={detail.spec} />
        </Section>
      )}
      {detail.taskList && (
        <Section title="Task 清单" defaultExpanded={false}>
          <MarkdownPreview content={detail.taskList} />
        </Section>
      )}
      {detail.workpad && (
        <Section title="workpad" defaultExpanded={false}>
          <MarkdownPreview content={detail.workpad} />
        </Section>
      )}

      <Section title={`运行记录（共 ${detail.creditTotal.toFixed(2)} credit）`} defaultExpanded={false}>
        <Table size="small" data-testid="runs">
          <TableHead>
            <TableRow>
              <TableCell>阶段</TableCell>
              <TableCell>结果</TableCell>
              <TableCell>原因</TableCell>
              <TableCell>credit</TableCell>
              <TableCell>开始</TableCell>
              <TableCell>结束</TableCell>
            </TableRow>
          </TableHead>
          <TableBody>
            {detail.runs.map((r) => (
              <TableRow key={r.run_id}>
                <TableCell>{r.stage ?? ''}</TableCell>
                <TableCell>{r.outcome}</TableCell>
                <TableCell>{r.reason ?? ''}</TableCell>
                <TableCell>{(r.credit_used ?? 0).toFixed(2)}</TableCell>
                <TableCell>{formatTime(r.started_at)}</TableCell>
                <TableCell>{formatTime(r.ended_at)}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Section>

      <Section title="审批记录" defaultExpanded={false}>
        <Table size="small">
          <TableBody>
            {detail.approvals.map((a) => (
              <TableRow key={a.id}>
                <TableCell>{a.gate}</TableCell>
                <TableCell>{a.approverName}</TableCell>
                <TableCell>{formatTime(a.approvedAt)}</TableCell>
                <TableCell>{a.invalidatedAt ? `已失效：${a.invalidatedReason ?? ''}` : '有效'}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Section>

      <TextDialog
        open={pending === 'cancel'}
        title="取消需求"
        label="取消理由（未合并的 Task MR 和子 Task 会被关闭，集成分支保留）"
        confirm="取消需求"
        danger
        busy={busy}
        onClose={() => setPending(null)}
        onSubmit={(t) => run(() => cancelRequirement(projectId, iid, t), '需求已取消')}
      />
      <TextDialog
        open={pending === 'back-spec' || pending === 'back-plan'}
        title={pending === 'back-spec' ? '退回到 Spec' : '退回到 Plan'}
        label="退回理由（目标阶段及之后的审批失效，集成分支和已合入的 Task 保留）"
        confirm="退回"
        busy={busy}
        onClose={() => setPending(null)}
        onSubmit={(t) => run(() => sendBack(projectId, iid, pending === 'back-spec' ? 'spec' : 'plan', t), '已退回')}
      />
      <TextDialog
        open={pending === 'merge-back'}
        title="退回开发"
        label="退回理由"
        confirm="退回"
        busy={busy}
        onClose={() => setPending(null)}
        onSubmit={(t) => run(() => mergeSendBack(projectId, iid, t), '已退回开发')}
      />
    </Box>
  );
}

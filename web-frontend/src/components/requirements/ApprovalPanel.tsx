import { useState } from 'react';
import { Alert, Box, Button, Chip, Link, Paper, Typography } from '@mui/material';
import MarkdownPreview from '../workbench/MarkdownPreview';
import { acceptChange, approve, reject, requestChanges, sendBack } from '../../api/requirements';
import type { Gate, Review } from '../../types/requirements';
import { GATE_CONTENT, TextDialog } from './common';

type Pending = null | 'changes' | 'reject' | 'back-spec' | 'back-plan';

/**
 * Gate decision (design §3.4, §4.1): G1 shows the intent and the admission
 * check, G2 the spec with "架构影响" highlighted, G3 the Task list and the
 * child Tasks. In development, approved content that changed is accepted
 * gate by gate or the requirement is sent back.
 */
export default function ApprovalPanel({
  projectId,
  review,
  onDone,
}: {
  projectId: number;
  review: Review;
  onDone: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [pending, setPending] = useState<Pending>(null);
  const gate = review.gate;

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError('');
    try {
      await fn();
      setPending(null);
      onDone();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const changed = review.changes.length > 0;
  if (!gate && !changed) return null;

  return (
    <Paper variant="outlined" sx={{ p: 2, display: 'flex', flexDirection: 'column', gap: 1.5 }} data-testid="approval-panel">
      {error && <Alert severity="error">{error}</Alert>}
      {gate && (
        <>
          <Box sx={{ display: 'flex', alignItems: 'center', gap: 1 }}>
            <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>
              {gate} 审批：{GATE_CONTENT[gate]}
            </Typography>
            {review.approvers.length > 0 && (
              <Chip size="small" variant="outlined" label={`审批人：${review.approvers.join('、')}`} />
            )}
          </Box>
          {gate === 'G1' && (
            <Box>
              <Typography variant="subtitle2" sx={{ mb: 0.5 }}>准入检查</Typography>
              {review.admission ? (
                <Box sx={{ bgcolor: '#f3f3fe', p: 1.5, borderRadius: 1 }} data-testid="admission">
                  <MarkdownPreview content={review.admission} />
                </Box>
              ) : (
                <Typography variant="body2" color="text.secondary">还没有准入检查。</Typography>
              )}
            </Box>
          )}
          {gate === 'G2' && (
            <Alert severity={review.architectureImpact ? 'info' : 'warning'} data-testid="architecture-impact">
              <Typography variant="subtitle2">架构影响</Typography>
              {review.architectureImpact ? (
                <MarkdownPreview content={review.architectureImpact} />
              ) : (
                'spec 中没有"架构影响"一节'
              )}
            </Alert>
          )}
          {gate === 'G3' && review.tasks.length > 0 && (
            <Box data-testid="review-tasks">
              <Typography variant="subtitle2">子 Task</Typography>
              {review.tasks.map((t) => (
                <Typography key={t.iid} variant="body2">
                  {t.webUrl ? <Link href={t.webUrl} target="_blank" rel="noreferrer">#{t.iid}</Link> : `#${t.iid}`} {t.title}
                  {t.closed ? '（已关闭）' : ''}
                </Typography>
              ))}
            </Box>
          )}
          <Box sx={{ border: '1px solid #e1e2ec', borderRadius: 1, p: 1.5, maxHeight: 480, overflow: 'auto' }}>
            {review.content ? (
              <MarkdownPreview content={review.content} />
            ) : (
              <Typography color="text.secondary">没有可审批的 {GATE_CONTENT[gate]}</Typography>
            )}
          </Box>
          {review.canDecide ? (
            <Box sx={{ display: 'flex', gap: 1 }}>
              <Button
                variant="contained"
                disabled={busy || !review.contentHash}
                onClick={() => run(() => approve(projectId, review.iid, gate, review.contentHash ?? ''))}
              >
                批准
              </Button>
              <Button variant="outlined" disabled={busy} onClick={() => setPending('changes')}>
                要求修改
              </Button>
              {gate === 'G1' && (
                <Button variant="outlined" color="error" disabled={busy} onClick={() => setPending('reject')}>
                  拒绝
                </Button>
              )}
            </Box>
          ) : (
            <Typography variant="body2" color="text.secondary">
              仅 {review.approvers.join('、') || '审批人'} 可以处理 {gate}。
            </Typography>
          )}
        </>
      )}
      {changed && (
        <>
          <Alert severity="warning">
            {review.approvalBlocked
              ? '审批之后内容被修改，开发已暂停（symphony/blocked）。接受变更或退回到 Spec / Plan。'
              : '以下关卡的审批与当前内容不一致。'}
          </Alert>
          {review.changes.map((c) => (
            <Box key={c.gate} sx={{ border: '1px solid #e1e2ec', borderRadius: 1, p: 1.5 }} data-testid={`change-${c.gate}`}>
              <Typography variant="subtitle2">
                {c.gate}：{GATE_CONTENT[c.gate]}
                {c.approvedBy ? `（原审批人 ${c.approvedBy}）` : '（没有审批记录）'}
              </Typography>
              {c.currentText ? (
                <Box sx={{ maxHeight: 320, overflow: 'auto' }}>
                  <MarkdownPreview content={c.currentText} />
                </Box>
              ) : (
                <Typography color="error">当前内容不存在，只能退回。</Typography>
              )}
            </Box>
          ))}
          <Box sx={{ display: 'flex', gap: 1 }}>
            <Button
              variant="contained"
              disabled={busy || review.changes.some((c) => !c.currentHash)}
              onClick={() =>
                run(() => {
                  const hashes: Partial<Record<Gate, string>> = {};
                  review.changes.forEach((c) => {
                    if (c.currentHash) hashes[c.gate] = c.currentHash;
                  });
                  return acceptChange(projectId, review.iid, hashes);
                })
              }
            >
              接受变更
            </Button>
            <Button variant="outlined" disabled={busy} onClick={() => setPending('back-spec')}>
              退回到 Spec
            </Button>
            <Button variant="outlined" disabled={busy} onClick={() => setPending('back-plan')}>
              退回到 Plan
            </Button>
          </Box>
        </>
      )}
      <TextDialog
        open={pending === 'changes'}
        title={`${gate ?? ''} 要求修改`}
        label="修改意见（会写入 issue 评论）"
        confirm="提交意见"
        busy={busy}
        onClose={() => setPending(null)}
        onSubmit={(t) => gate && run(() => requestChanges(projectId, review.iid, gate, t))}
      />
      <TextDialog
        open={pending === 'reject'}
        title="拒绝需求"
        label="拒绝理由"
        confirm="拒绝并关闭"
        danger
        busy={busy}
        onClose={() => setPending(null)}
        onSubmit={(t) => run(() => reject(projectId, review.iid, t))}
      />
      <TextDialog
        open={pending === 'back-spec' || pending === 'back-plan'}
        title={pending === 'back-spec' ? '退回到 Spec' : '退回到 Plan'}
        label="退回理由"
        confirm="退回"
        busy={busy}
        onClose={() => setPending(null)}
        onSubmit={(t) => run(() => sendBack(projectId, review.iid, pending === 'back-spec' ? 'spec' : 'plan', t))}
      />
    </Paper>
  );
}

import { useState } from 'react';
import { Button, Chip, Dialog, DialogActions, DialogContent, DialogTitle, TextField } from '@mui/material';
import type { Gate, InboxKind, Stage } from '../../types/requirements';

export const STAGE_LABEL: Record<Stage, string> = {
  intent: '起草 intent',
  intent_review: 'G1 待审批',
  spec: 'AI 写 spec',
  spec_review: 'G2 待审批',
  plan: 'AI 拆 Task',
  plan_review: 'G3 待审批',
  todo: '排队',
  in_progress: '开发中',
  merging: '合并中',
  merge_review: '待确认合并',
};

export const GATE_CONTENT: Record<Gate, string> = {
  G1: 'intent',
  G2: 'spec',
  G3: 'Task 清单',
};

export const INBOX_KIND_LABEL: Record<InboxKind, string> = {
  gate: '待审批',
  approval_changed: '审批内容已变化',
  question: 'agent 提问',
  failed: '失败',
  merge_review: '待确认合并',
  intent_draft: '待修改',
  merged: '已合并',
};

const HUMAN: Stage[] = ['intent', 'intent_review', 'spec_review', 'plan_review', 'merge_review'];

export function StageChip({ stage, blocked, failed }: { stage: Stage | null; blocked?: boolean; failed?: boolean }) {
  if (failed) return <Chip size="small" color="error" label="失败" />;
  if (blocked) return <Chip size="small" color="warning" label="阻塞" />;
  if (!stage) return <Chip size="small" label="无状态" />;
  return <Chip size="small" color={HUMAN.includes(stage) ? 'warning' : 'primary'} variant="outlined" label={STAGE_LABEL[stage]} />;
}

/** Development stages: send back to Spec / Plan is possible (§3.5). */
export const DEVELOPMENT: Stage[] = ['todo', 'in_progress', 'merging', 'merge_review'];

export function formatTime(iso: string | null | undefined): string {
  if (!iso) return '';
  const t = new Date(iso);
  if (Number.isNaN(t.getTime())) return iso;
  return t.toLocaleString('zh-CN', { hour12: false });
}

/** Text input dialog: opinions, reasons, answers. Empty text is not sent. */
export function TextDialog({
  open,
  title,
  label,
  confirm,
  danger,
  busy,
  onClose,
  onSubmit,
}: {
  open: boolean;
  title: string;
  label: string;
  confirm: string;
  danger?: boolean;
  busy?: boolean;
  onClose: () => void;
  onSubmit: (text: string) => void;
}) {
  const [text, setText] = useState('');
  return (
    <Dialog open={open} onClose={onClose} fullWidth maxWidth="sm">
      <DialogTitle>{title}</DialogTitle>
      <DialogContent>
        <TextField
          autoFocus
          fullWidth
          multiline
          minRows={3}
          label={label}
          value={text}
          onChange={(e) => setText(e.target.value)}
          sx={{ mt: 1 }}
        />
      </DialogContent>
      <DialogActions>
        <Button onClick={onClose}>取消</Button>
        <Button
          variant="contained"
          color={danger ? 'error' : 'primary'}
          disabled={busy || !text.trim()}
          onClick={() => onSubmit(text.trim())}
        >
          {confirm}
        </Button>
      </DialogActions>
    </Dialog>
  );
}

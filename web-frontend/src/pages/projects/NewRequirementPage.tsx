import { useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate, useParams, useSearchParams } from 'react-router-dom';
import {
  Alert,
  Box,
  Button,
  CircularProgress,
  Link,
  MenuItem,
  Paper,
  Tab,
  Tabs,
  TextField,
  ToggleButton,
  ToggleButtonGroup,
  Typography,
} from '@mui/material';
import AttachFileIcon from '@mui/icons-material/AttachFile';
import MarkdownPreview from '../../components/workbench/MarkdownPreview';
import {
  chat,
  findSimilar,
  getNewContext,
  getRequirement,
  resubmitRequirement,
  submitRequirement,
  uploadAttachment,
} from '../../api/requirements';
import type { ChatMessage, Draft, Kind, NewContext, SimilarIssue } from '../../types/requirements';

/** Text the similar-issue search uses: title plus 目标 / 现象 (design §4.2). */
export function similarityText(draft: Pick<Draft, 'title' | 'description'>): string {
  const parts = [draft.title.trim()];
  const lines = draft.description.split('\n');
  let take = false;
  for (const line of lines) {
    if (line.startsWith('## ')) {
      const t = line.slice(3).trim();
      take = t === '目标' || t === '现象';
      continue;
    }
    if (take && line.trim() && !line.trim().startsWith('<!--')) parts.push(line.trim());
  }
  return parts.filter(Boolean).join(' ').slice(0, 300);
}

/** Debounce for the similar-issue search (design §4.2: 2 s). */
export const SIMILAR_DEBOUNCE_MS = 2000;

/**
 * New requirement (design §4.1): a conversation with the LLM fills the
 * intent or defect template; the person sees and edits the rendered
 * preview, picks the track and milestone, and submits to G1. `?iid=`
 * continues a requirement sent back to Intent by G1.
 */
export default function NewRequirementPage() {
  const params = useParams<{ id: string }>();
  const projectId = Number(params.id);
  const [search] = useSearchParams();
  const resubmitIid = Number(search.get('iid')) || null;
  const navigate = useNavigate();

  const [ctx, setCtx] = useState<NewContext | null>(null);
  const [draft, setDraft] = useState<Draft>({ kind: 'feature', title: '', description: '' });
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [input, setInput] = useState('');
  const [sending, setSending] = useState(false);
  const [track, setTrack] = useState<'full' | 'plan'>('full');
  const [milestoneId, setMilestoneId] = useState<number | ''>('');
  const [assignee, setAssignee] = useState('');
  const [dependsOn, setDependsOn] = useState('');
  const [similar, setSimilar] = useState<SimilarIssue[]>([]);
  const [tab, setTab] = useState(0);
  const [error, setError] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [uploading, setUploading] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let cancelled = false;
    getNewContext(projectId)
      .then(async (c) => {
        if (cancelled) return;
        setCtx(c);
        if (resubmitIid) {
          const d = await getRequirement(projectId, resubmitIid);
          if (!cancelled) setDraft({ kind: d.kind, title: d.title, description: d.description });
        } else {
          setDraft((old) => (old.description ? old : { ...old, description: c.templates.feature }));
        }
      })
      .catch((e: Error) => !cancelled && setError(e.message));
    return () => {
      cancelled = true;
    };
  }, [projectId, resubmitIid]);

  const query = useMemo(() => similarityText(draft), [draft]);
  useEffect(() => {
    if (query.length < 2) {
      setSimilar([]);
      return;
    }
    const t = setTimeout(() => {
      findSimilar(projectId, query, resubmitIid ?? undefined)
        .then(setSimilar)
        .catch(() => undefined);
    }, SIMILAR_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [projectId, query, resubmitIid]);

  const setKind = (kind: Kind) => {
    if (!ctx) return;
    setDraft((d) => {
      const untouched = !d.description.trim() || d.description === ctx.templates.feature || d.description === ctx.templates.bug;
      return { ...d, kind, description: untouched ? ctx.templates[kind] : d.description };
    });
  };

  const send = async () => {
    const text = input.trim();
    if (!text || sending) return;
    const next: ChatMessage[] = [...messages, { role: 'user', content: text }];
    setMessages(next);
    setInput('');
    setSending(true);
    setError('');
    try {
      const r = await chat(projectId, { messages: next, draft, ...(resubmitIid ? { iid: resubmitIid } : {}) });
      setDraft(r.draft);
      setMessages([...next, { role: 'assistant', content: r.reply || '（草稿已更新）' }]);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSending(false);
    }
  };

  const upload = async (files: FileList | File[] | null) => {
    if (!files || files.length === 0) return;
    setUploading(true);
    setError('');
    try {
      for (const f of Array.from(files)) {
        const r = await uploadAttachment(projectId, f);
        setDraft((d) => ({ ...d, description: `${d.description.trimEnd()}\n\n${r.markdown}\n` }));
        setMessages((m) => [...m, { role: 'user', content: `（已上传附件 ${r.filename}，见正文末尾）` }]);
      }
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setUploading(false);
    }
  };

  const submit = async () => {
    setSubmitting(true);
    setError('');
    try {
      if (resubmitIid) {
        await resubmitRequirement(projectId, resubmitIid, { title: draft.title, description: draft.description, kind: draft.kind });
        navigate(`/projects/${projectId}/requirements/${resubmitIid}`);
        return;
      }
      const deps = dependsOn
        .split(/[\s,，]+/)
        .map((s) => Number(s.replace('#', '')))
        .filter((n) => Number.isInteger(n) && n > 0);
      const r = await submitRequirement(projectId, {
        kind: draft.kind,
        title: draft.title,
        description: draft.description,
        track,
        milestoneId: milestoneId === '' ? null : milestoneId,
        assignee: assignee.trim() || null,
        dependsOn: deps,
      });
      navigate(`/projects/${projectId}/requirements/${r.iid}`);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSubmitting(false);
    }
  };

  if (!ctx) return error ? <Alert severity="error">{error}</Alert> : <CircularProgress />;

  return (
    <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
      <Typography variant="h6" sx={{ fontWeight: 600 }}>
        {resubmitIid ? `修改需求 #${resubmitIid}` : '新建需求'}
      </Typography>
      {error && <Alert severity="error">{error}</Alert>}
      {!ctx.architecture.present && (
        <Alert severity="info">项目还没有架构文档（docs/architecture.md），AI 只能根据对话和相似 issue 判断。</Alert>
      )}
      <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr', md: '2fr 3fr' }, gap: 2, alignItems: 'start' }}>
        <Paper variant="outlined" sx={{ p: 2, display: 'flex', flexDirection: 'column', gap: 1 }}>
          <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>和 AI 澄清需求</Typography>
          {!ctx.aiAvailable && <Alert severity="warning">AI 服务未配置，请直接在右侧填写。</Alert>}
          <Box sx={{ display: 'flex', flexDirection: 'column', gap: 1, maxHeight: 420, overflow: 'auto' }} data-testid="chat">
            {messages.length === 0 && (
              <Typography variant="body2" color="text.secondary">
                用一句话说要做什么，可以粘贴截图或上传附件。AI 会边问边填写右侧的草稿。
              </Typography>
            )}
            {messages.map((m, i) => (
              <Box
                key={i}
                sx={{
                  alignSelf: m.role === 'user' ? 'flex-end' : 'flex-start',
                  bgcolor: m.role === 'user' ? '#dbe1ff' : '#f3f3fe',
                  px: 1.5,
                  py: 1,
                  borderRadius: 2,
                  maxWidth: '90%',
                  whiteSpace: 'pre-wrap',
                  fontSize: 14,
                }}
              >
                {m.content}
              </Box>
            ))}
            {sending && <CircularProgress size={20} />}
          </Box>
          <TextField
            multiline
            minRows={2}
            placeholder="描述需求，Enter 发送，Shift+Enter 换行"
            value={input}
            disabled={!ctx.aiAvailable}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault();
                void send();
              }
            }}
            onPaste={(e) => {
              if (e.clipboardData.files.length > 0) {
                e.preventDefault();
                void upload(e.clipboardData.files);
              }
            }}
          />
          <Box sx={{ display: 'flex', gap: 1 }}>
            <Button variant="contained" disabled={!ctx.aiAvailable || sending || !input.trim()} onClick={() => void send()}>
              发送
            </Button>
            <Button startIcon={<AttachFileIcon />} disabled={uploading} onClick={() => fileRef.current?.click()}>
              {uploading ? '上传中…' : '附件'}
            </Button>
            <input
              ref={fileRef}
              type="file"
              hidden
              multiple
              data-testid="file-input"
              onChange={(e) => {
                void upload(e.target.files);
                e.target.value = '';
              }}
            />
          </Box>
          {similar.length > 0 && (
            <Box data-testid="similar">
              <Typography variant="subtitle2">相似 issue</Typography>
              {similar.map((s) => (
                <Typography key={s.iid} variant="body2">
                  <Link href={s.webUrl} target="_blank" rel="noreferrer">#{s.iid}</Link> {s.title}（{s.state}，{Math.round(s.score * 100)}%）
                </Typography>
              ))}
            </Box>
          )}
        </Paper>

        <Paper variant="outlined" sx={{ p: 2, display: 'flex', flexDirection: 'column', gap: 1.5 }}>
          <Box sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
            <ToggleButtonGroup size="small" exclusive value={draft.kind} onChange={(_, v) => v && setKind(v)}>
              <ToggleButton value="feature">需求</ToggleButton>
              <ToggleButton value="bug">缺陷</ToggleButton>
            </ToggleButtonGroup>
            {!resubmitIid && (
              <TextField
                select
                size="small"
                label="路径"
                value={track}
                onChange={(e) => setTrack(e.target.value as 'full' | 'plan')}
                sx={{ minWidth: 160 }}
              >
                <MenuItem value="full">完整流程（G1 起）</MenuItem>
                {ctx.canChoosePlanTrack && <MenuItem value="plan">从 Plan 开始</MenuItem>}
              </TextField>
            )}
          </Box>
          <TextField
            label="标题"
            size="small"
            value={draft.title}
            onChange={(e) => setDraft((d) => ({ ...d, title: e.target.value }))}
          />
          <Tabs value={tab} onChange={(_, v) => setTab(v)}>
            <Tab label="预览" />
            <Tab label="编辑" />
          </Tabs>
          {tab === 0 ? (
            <Box sx={{ border: '1px solid #e1e2ec', borderRadius: 1, minHeight: 300, maxHeight: 560, overflow: 'auto' }}>
              <MarkdownPreview content={draft.description} />
            </Box>
          ) : (
            <TextField
              multiline
              minRows={16}
              value={draft.description}
              inputProps={{ 'aria-label': '正文' }}
              onChange={(e) => setDraft((d) => ({ ...d, description: e.target.value }))}
            />
          )}
          {!resubmitIid && (
            <Box sx={{ display: 'grid', gridTemplateColumns: '1fr 1fr 1fr', gap: 1 }}>
              <TextField
                select
                size="small"
                label="里程碑"
                value={milestoneId}
                onChange={(e) => setMilestoneId(e.target.value === '' ? '' : Number(e.target.value))}
              >
                <MenuItem value="">不选</MenuItem>
                {ctx.milestones.map((m) => (
                  <MenuItem key={m.id} value={m.id}>{m.title}</MenuItem>
                ))}
              </TextField>
              <TextField size="small" label="负责人（GitLab 用户名）" value={assignee} onChange={(e) => setAssignee(e.target.value)} />
              <TextField size="small" label="依赖的 issue（如 #12, #15）" value={dependsOn} onChange={(e) => setDependsOn(e.target.value)} />
            </Box>
          )}
          <Box>
            <Button variant="contained" disabled={submitting || !draft.title.trim()} onClick={() => void submit()}>
              {resubmitIid ? '重新提交审批' : track === 'plan' ? '提交（从 Plan 开始）' : '提交 G1 审批'}
            </Button>
          </Box>
        </Paper>
      </Box>
    </Box>
  );
}

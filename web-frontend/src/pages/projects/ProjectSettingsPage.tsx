import { useState, useEffect, useCallback } from 'react';
import { useParams, useNavigate } from 'react-router-dom';
import {
  Box,
  Typography,
  Card,
  CardContent,
  TextField,
  Button,
  Tabs,
  Tab,
  Snackbar,
  Alert,
  Skeleton,
  CircularProgress,
  Chip,
  Switch,
  FormControlLabel,
} from '@mui/material';
import { WarningAmber } from '@mui/icons-material';
import ConfirmDialog from '../../components/ConfirmDialog';
import WorkflowEditor from '../../components/WorkflowEditor';
import ServiceControlPanel from '../../components/ServiceControlPanel';
import ProjectReposEditor from '../../components/projects/ProjectReposEditor';
import GateApproversEditor from '../../components/projects/GateApproversEditor';
import DocTemplatesEditor from '../../components/projects/DocTemplatesEditor';
import SignalKeysEditor from '../../components/projects/SignalKeysEditor';
import HarnessSettingsEditor from '../../components/projects/HarnessSettingsEditor';
import ProjectOrgConfigPanel from '../../components/projects/ProjectOrgConfigPanel';
import { useAuthStore } from '../../store/auth';
import ProjectTokenAlert from '../../components/projects/ProjectTokenAlert';
import { getProject, updateProject, deleteProject, getServiceStatus, startService, stopService, restartService } from '../../api/projects';
import { getWorkflow, updateWorkflow, resetWorkflow } from '../../api/workflow';
import type { Project, ServiceStatusData, WorkflowData } from '../../types';

interface SnackState {
  open: boolean;
  message: string;
  severity: 'success' | 'error';
}

interface TabPanelProps {
  children: React.ReactNode;
  value: number;
  index: number;
}

function TabPanel({ children, value, index }: TabPanelProps) {
  if (value !== index) return null;
  return (
    <Box role="tabpanel" sx={{ pt: 3 }}>
      {children}
    </Box>
  );
}

export default function ProjectSettingsPage() {
  const { id } = useParams<{ id: string }>();
  const navigate = useNavigate();
  const projectId = Number(id);
  const currentUserId = useAuthStore((s) => s.user?.id);

  const [tab, setTab] = useState(0);
  const [loading, setLoading] = useState(true);
  const [project, setProject] = useState<Project | null>(null);
  const [snack, setSnack] = useState<SnackState>({ open: false, message: '', severity: 'success' });

  // Basic info state
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [defaultBranch, setDefaultBranch] = useState('');
  const [basicSaving, setBasicSaving] = useState(false);

  // Workflow state
  const [workflow, setWorkflow] = useState<WorkflowData | null>(null);
  const [workflowLoading, setWorkflowLoading] = useState(false);
  const [workflowSaving, setWorkflowSaving] = useState(false);
  const [workflowResetting, setWorkflowResetting] = useState(false);
  const [resetConfirmOpen, setResetConfirmOpen] = useState(false);

  // Service state
  const [serviceStatus, setServiceStatus] = useState<ServiceStatusData | null>(null);
  const [serviceLoading, setServiceLoading] = useState(false);
  const [actionLoading, setActionLoading] = useState<string | null>(null);
  const [autoRestart, setAutoRestart] = useState(true);
  const [maxAgents, setMaxAgents] = useState(2);
  const [configSaving, setConfigSaving] = useState(false);

  // Danger zone
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [deleteLoading, setDeleteLoading] = useState(false);

  // Agent config state
  const [hooksAfterCreate, setHooksAfterCreate] = useState('');
  const [hooksBeforeRemove, setHooksBeforeRemove] = useState('');
  const [codexCommand, setCodexCommand] = useState('');
  const [codexApprovalPolicy, setCodexApprovalPolicy] = useState('never');
  const [codexSandbox, setCodexSandbox] = useState('workspace-write');
  const [agentConfigSaving, setAgentConfigSaving] = useState(false);

  // Testing agent config state
  const [testingEnabled, setTestingEnabled] = useState(false);
  const [testingMaxTurns, setTestingMaxTurns] = useState(12);
  const [validationGate, setValidationGate] = useState(false);
  const [aiReviewEnabled, setAiReviewEnabled] = useState(false);
  const [aiReviewBlock, setAiReviewBlock] = useState(false);
  const [fastTrackLabels, setFastTrackLabels] = useState('');
  const [testingConfigSaving, setTestingConfigSaving] = useState(false);

  const showSnack = (message: string, severity: 'success' | 'error') => {
    setSnack({ open: true, message, severity });
  };

  const loadProject = useCallback(async () => {
    try {
      const p = await getProject(projectId);
      setProject(p);
      setName(p.name);
      setDescription(p.description || '');
      setDefaultBranch(p.default_branch);
      setAutoRestart(p.auto_restart);
      setMaxAgents(p.max_concurrent_agents);
      setHooksAfterCreate(p.hooks_after_create || '');
      setHooksBeforeRemove(p.hooks_before_remove || '');
      setCodexCommand(p.codex_command || '');
      setCodexApprovalPolicy(p.codex_approval_policy || 'never');
      setCodexSandbox(p.codex_sandbox || 'workspace-write');
      setTestingEnabled(p.testing_enabled);
      setTestingMaxTurns(p.testing_max_turns);
      setValidationGate(Boolean(p.validation_gate));
      setAiReviewEnabled(Boolean(p.ai_review_enabled));
      setAiReviewBlock(Boolean(p.ai_review_block));
      setFastTrackLabels(p.fast_track_labels ?? '');
    } catch (err: any) {
      showSnack(err?.message || '加载项目失败', 'error');
    } finally {
      setLoading(false);
    }
  }, [projectId]);

  useEffect(() => {
    loadProject();
  }, [loadProject]);

  // Load workflow when tab changes
  useEffect(() => {
    if (tab === 1 && !workflow) {
      setWorkflowLoading(true);
      getWorkflow(projectId)
        .then(setWorkflow)
        .catch((err: any) => showSnack(err?.message || '加载工作流失败', 'error'))
        .finally(() => setWorkflowLoading(false));
    }
  }, [tab, projectId, workflow]);

  // Load service status when tab changes
  useEffect(() => {
    if (tab === 2 && !serviceStatus) {
      setServiceLoading(true);
      getServiceStatus(projectId)
        .then(setServiceStatus)
        .catch((err: any) => showSnack(err?.message || '加载服务状态失败', 'error'))
        .finally(() => setServiceLoading(false));
    }
  }, [tab, projectId, serviceStatus]);

  // Basic info save
  const handleBasicSave = async () => {
    setBasicSaving(true);
    try {
      const updated = await updateProject(projectId, {
        name: name.trim(),
        description: description.trim() || undefined,
        default_branch: defaultBranch.trim(),
      });
      setProject(updated);
      showSnack('项目信息已更新', 'success');
    } catch (err: any) {
      showSnack(err?.message || '更新失败', 'error');
    } finally {
      setBasicSaving(false);
    }
  };

  // Workflow save
  const handleWorkflowSave = async (mode: 'default' | 'custom', content: string) => {
    setWorkflowSaving(true);
    try {
      const updated = await updateWorkflow(projectId, {
        template_mode: mode,
        content: mode === 'custom' ? content : undefined,
      });
      setWorkflow(updated);
      showSnack('工作流配置已保存', 'success');
    } catch (err: any) {
      showSnack(err?.message || '保存失败', 'error');
    } finally {
      setWorkflowSaving(false);
    }
  };

  // Workflow reset
  const handleWorkflowReset = async () => {
    setResetConfirmOpen(false);
    setWorkflowResetting(true);
    try {
      const updated = await resetWorkflow(projectId);
      setWorkflow(updated);
      showSnack('已重置为默认模板', 'success');
    } catch (err: any) {
      showSnack(err?.message || '重置失败', 'error');
    } finally {
      setWorkflowResetting(false);
    }
  };

  // Service actions
  const handleServiceAction = async (action: 'start' | 'stop' | 'restart') => {
    setActionLoading(action);
    try {
      let result: ServiceStatusData;
      switch (action) {
        case 'start':
          result = await startService(projectId);
          break;
        case 'stop':
          result = await stopService(projectId);
          break;
        case 'restart':
          result = await restartService(projectId);
          break;
      }
      setServiceStatus(result);
      showSnack(
        action === 'start' ? '服务已启动' : action === 'stop' ? '服务已停止' : '服务已重启',
        'success',
      );
    } catch (err: any) {
      showSnack(err?.message || '操作失败', 'error');
    } finally {
      setActionLoading(null);
    }
  };

  // Save service config
  const handleSaveConfig = async () => {
    setConfigSaving(true);
    try {
      const updated = await updateProject(projectId, {
        auto_restart: autoRestart,
        max_concurrent_agents: maxAgents,
      });
      setProject(updated);
      showSnack('服务配置已保存', 'success');
    } catch (err: any) {
      showSnack(err?.message || '保存失败', 'error');
    } finally {
      setConfigSaving(false);
    }
  };

  const configChanged =
    project !== null &&
    (autoRestart !== project.auto_restart || maxAgents !== project.max_concurrent_agents);

  // Save agent config
  const handleAgentConfigSave = async () => {
    setAgentConfigSaving(true);
    try {
      const updated = await updateProject(projectId, {
        hooks_after_create: hooksAfterCreate || undefined,
        hooks_before_remove: hooksBeforeRemove || undefined,
        codex_command: codexCommand || undefined,
        codex_approval_policy: codexApprovalPolicy || undefined,
        codex_sandbox: codexSandbox || undefined,
      });
      setProject(updated);
      showSnack('Agent 配置已保存', 'success');
    } catch (err: any) {
      showSnack(err?.message || '保存失败', 'error');
    } finally {
      setAgentConfigSaving(false);
    }
  };

  const agentConfigChanged =
    project !== null &&
    (hooksAfterCreate !== (project.hooks_after_create || '') ||
      hooksBeforeRemove !== (project.hooks_before_remove || '') ||
      codexCommand !== (project.codex_command || '') ||
      codexApprovalPolicy !== (project.codex_approval_policy || 'never') ||
      codexSandbox !== (project.codex_sandbox || 'workspace-write'));

  // Testing agent config
  const handleTestingConfigSave = async () => {
    setTestingConfigSaving(true);
    try {
      const updated = await updateProject(projectId, {
        testing_enabled: testingEnabled,
        testing_max_turns: testingMaxTurns,
        validation_gate: validationGate,
        ai_review_enabled: aiReviewEnabled,
        ai_review_block: aiReviewBlock,
        fast_track_labels: fastTrackLabels,
      });
      setProject(updated);
      showSnack('验证配置已保存，重启项目服务后生效', 'success');
    } catch (err: any) {
      showSnack(err?.message || '保存失败', 'error');
    } finally {
      setTestingConfigSaving(false);
    }
  };

  const testingConfigChanged =
    project !== null &&
    (testingEnabled !== project.testing_enabled ||
      testingMaxTurns !== project.testing_max_turns ||
      validationGate !== Boolean(project.validation_gate) ||
      aiReviewEnabled !== Boolean(project.ai_review_enabled) ||
      aiReviewBlock !== Boolean(project.ai_review_block) ||
      fastTrackLabels !== (project.fast_track_labels ?? ''));

  // Delete project
  const handleDelete = async () => {
    setDeleteLoading(true);
    try {
      await deleteProject(projectId);
      showSnack('项目已删除', 'success');
      navigate('/projects', { replace: true });
    } catch (err: any) {
      showSnack(err?.message || '删除失败', 'error');
      setDeleteOpen(false);
    } finally {
      setDeleteLoading(false);
    }
  };

  const basicChanged =
    project !== null &&
    (name.trim() !== project.name ||
      (description.trim() || '') !== (project.description || '') ||
      defaultBranch.trim() !== project.default_branch);

  if (loading) {
    return (
      <Box>
        <Skeleton variant="text" width={200} height={40} sx={{ mb: 3 }} />
        <Skeleton variant="rounded" height={400} sx={{ borderRadius: '8px' }} />
      </Box>
    );
  }

  if (!project) {
    return (
      <Box sx={{ textAlign: 'center', py: 6 }}>
        <Typography variant="h6" color="text.secondary">
          项目不存在或无权访问
        </Typography>
      </Box>
    );
  }

  return (
    <Box>
      {/* Page Title */}
      <Typography variant="h5" color="text.primary" sx={{ mb: 3 }}>
        项目设置 - {project.name}
      </Typography>
      <ProjectTokenAlert projectId={projectId} />

      {/* Tabs */}
      <Card>
        <CardContent sx={{ p: 3 }}>
          <Tabs
            value={tab}
            onChange={(_, v) => setTab(v)}
            aria-label="项目设置标签页"
            sx={{
              borderBottom: '1px solid #c3c6d7',
              '& .MuiTab-root': { textTransform: 'none', fontWeight: 500 },
            }}
          >
            <Tab label="基本信息" />
            <Tab label="工作流" />
            <Tab label="服务控制" />
            <Tab label="Agent 配置" />
            <Tab label="关联仓库" />
            <Tab label="文档模板" />
            <Tab label="信号接入" />
            <Tab label="需求流程" />
            <Tab label="危险操作" />
          </Tabs>

          {/* Tab 1: Basic Info */}
          <TabPanel value={tab} index={0}>
            <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2.5, maxWidth: 500 }}>
              <TextField
                label="项目名称"
                value={name}
                onChange={(e) => setName(e.target.value)}
                fullWidth
              />
              <TextField
                label="项目描述"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                fullWidth
                multiline
                rows={3}
              />
              <TextField
                label="默认分支"
                value={defaultBranch}
                onChange={(e) => setDefaultBranch(e.target.value)}
                fullWidth
              />
              <Box>
                <Typography variant="body2" color="text.secondary" sx={{ mb: 0.5 }}>
                  Git URL
                </Typography>
                <Box sx={{ display: 'flex', alignItems: 'center', gap: 1 }}>
                  <Chip
                    label={project.platform}
                    size="small"
                    color="primary"
                    variant="outlined"
                  />
                  <Typography variant="subtitle2" sx={{ fontFamily: 'monospace', wordBreak: 'break-all' }}>
                    {project.git_url}
                  </Typography>
                </Box>
              </Box>
            </Box>
            <Box sx={{ display: 'flex', justifyContent: 'flex-end', mt: 3 }}>
              <Button
                variant="contained"
                onClick={handleBasicSave}
                disabled={!basicChanged || basicSaving}
                startIcon={basicSaving ? <CircularProgress size={16} color="inherit" /> : undefined}
              >
                保存
              </Button>
            </Box>
            <Typography variant="subtitle1" sx={{ fontWeight: 600, mt: 4, mb: 1 }}>
              闸门审批人
            </Typography>
            {tab === 0 && <GateApproversEditor projectId={projectId} />}
            <Typography variant="subtitle1" sx={{ fontWeight: 600, mt: 4, mb: 1 }}>
              组织规则
            </Typography>
            {tab === 0 && <ProjectOrgConfigPanel projectId={projectId} />}
          </TabPanel>

          {/* Tab 2: Workflow */}
          <TabPanel value={tab} index={1}>
            {workflowLoading ? (
              <Box sx={{ display: 'flex', justifyContent: 'center', py: 4 }}>
                <CircularProgress size={32} />
              </Box>
            ) : workflow ? (
              <WorkflowEditor
                templateMode={workflow.template_mode}
                content={workflow.content}
                updatedAt={workflow.updated_at}
                saving={workflowSaving}
                onSave={handleWorkflowSave}
                onReset={() => setResetConfirmOpen(true)}
                resetting={workflowResetting}
              />
            ) : null}
          </TabPanel>

          {/* Tab 3: Service Control */}
          <TabPanel value={tab} index={2}>
            <ServiceControlPanel
              status={serviceStatus}
              loading={serviceLoading}
              actionLoading={actionLoading}
              autoRestart={autoRestart}
              maxConcurrentAgents={maxAgents}
              onStart={() => handleServiceAction('start')}
              onStop={() => handleServiceAction('stop')}
              onRestart={() => handleServiceAction('restart')}
              onAutoRestartChange={setAutoRestart}
              onMaxAgentsChange={setMaxAgents}
              onSaveConfig={handleSaveConfig}
              configSaving={configSaving}
              configChanged={configChanged}
            />
          </TabPanel>

          {/* Tab 4: Agent Config */}
          <TabPanel value={tab} index={3}>
            <Box sx={{ display: 'flex', flexDirection: 'column', gap: 3, maxWidth: 600 }}>
              <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>
                Hooks 配置
              </Typography>
              <TextField
                label="after_create"
                helperText={
                  project?.platform === 'gitlab'
                    ? 'Agent workspace 创建后执行的脚本（如依赖安装）。GitLab 项目的仓库由 Symphony 检出到工作区根目录，这里不要再 git clone'
                    : 'Agent workspace 创建后执行的脚本（如 git clone、依赖安装）'
                }
                value={hooksAfterCreate}
                onChange={(e) => setHooksAfterCreate(e.target.value)}
                fullWidth
                multiline
                rows={4}
                sx={{ '& .MuiInputBase-root': { fontFamily: 'monospace', fontSize: '13px' } }}
              />
              <TextField
                label="before_remove"
                helperText="Agent workspace 移除前执行的清理脚本"
                value={hooksBeforeRemove}
                onChange={(e) => setHooksBeforeRemove(e.target.value)}
                fullWidth
                multiline
                rows={3}
                sx={{ '& .MuiInputBase-root': { fontFamily: 'monospace', fontSize: '13px' } }}
              />

              <Typography variant="subtitle1" sx={{ fontWeight: 600, mt: 2 }}>
                Codex 配置
              </Typography>
              <TextField
                label="command"
                helperText="Codex 启动命令（如 codex app-server ...）；留空则使用「系统配置」里的 codex.default_command"
                value={codexCommand}
                onChange={(e) => setCodexCommand(e.target.value)}
                fullWidth
                sx={{ '& .MuiInputBase-root': { fontFamily: 'monospace', fontSize: '13px' } }}
              />
              <TextField
                label="approval_policy"
                helperText="审批策略：never / auto-edit / manual"
                value={codexApprovalPolicy}
                onChange={(e) => setCodexApprovalPolicy(e.target.value)}
                fullWidth
              />
              <TextField
                label="thread_sandbox"
                helperText="沙箱模式：workspace-write / full-access"
                value={codexSandbox}
                onChange={(e) => setCodexSandbox(e.target.value)}
                fullWidth
              />
            </Box>
            <Box sx={{ display: 'flex', justifyContent: 'flex-end', mt: 3 }}>
              <Button
                variant="contained"
                onClick={handleAgentConfigSave}
                disabled={!agentConfigChanged || agentConfigSaving}
                startIcon={agentConfigSaving ? <CircularProgress size={16} color="inherit" /> : undefined}
              >
                保存
              </Button>
            </Box>

            {/* Testing Agent Config */}
            <Box sx={{ display: 'flex', flexDirection: 'column', gap: 3, maxWidth: 600, mt: 5 }}>
              <Typography variant="subtitle1" sx={{ fontWeight: 600 }}>
                验证与测试
              </Typography>
              <Typography variant="body2" color="text.secondary">
                开发 Agent 会在交付前用验证子 Agent 执行默认验证方案（构建、静态检查、单元/集成测试，条件满足时 API 测试和 E2E），并把验证表写进 workpad。
              </Typography>
              <FormControlLabel
                control={
                  <Switch
                    checked={validationGate}
                    onChange={(e) => setValidationGate(e.target.checked)}
                    inputProps={{ 'aria-label': '启用验证门禁' }}
                  />
                }
                label="启用验证门禁"
              />
              <Typography variant="caption" color="text.secondary" sx={{ mt: -2 }}>
                开启后，Issue 进入人工审核时 Symphony 会检查 workpad 中的验证表、提交是否已推送、底线步骤是否通过；不满足时加 validation-missing 标签。单仓库项目需使用新的工作区布局。
              </Typography>
              <Alert severity="warning" sx={{ py: 0 }}>
                E2E：可在 Issue 描述中写 <code>## E2E</code> 段提供测试 token。token 会出现在 Issue、AI 提示词和会话记录中，只能使用开发环境、最小权限、短期有效的 token，用完作废。
              </Alert>
              <FormControlLabel
                control={
                  <Switch
                    checked={testingEnabled}
                    onChange={(e) => setTestingEnabled(e.target.checked)}
                  />
                }
                label="启用独立测试 Agent（可选，只复核开发阶段未通过、未验证和跳过的项）"
              />
              <TextField
                label="最大 Turns"
                type="number"
                helperText="测试 Agent 单次执行的最大对话轮数（5-30）"
                value={testingMaxTurns}
                onChange={(e) => {
                  const v = parseInt(e.target.value, 10);
                  if (!isNaN(v)) setTestingMaxTurns(Math.min(30, Math.max(5, v)));
                }}
                fullWidth
                inputProps={{ min: 5, max: 30 }}
                disabled={!testingEnabled}
              />
              <Typography variant="subtitle1" sx={{ fontWeight: 600, mt: 2 }}>
                AI 审查
              </Typography>
              <FormControlLabel
                control={
                  <Switch
                    checked={aiReviewEnabled}
                    onChange={(e) => {
                      setAiReviewEnabled(e.target.checked);
                      if (!e.target.checked) setAiReviewBlock(false);
                    }}
                    inputProps={{ 'aria-label': '启用 AI 审查' }}
                  />
                }
                label="启用 AI 审查"
              />
              <Typography variant="caption" color="text.secondary" sx={{ mt: -2 }}>
                Issue 交给人工审核时，Symphony 另起只读的 Codex 会话，按仓库根目录的 REVIEW.md（没有时用内置规则）对照 spec.md、plan.md 审查 PR，并在 PR 上发出按严重度排序的结论。结论供人参考，不替代人工批准。
              </Typography>
              <FormControlLabel
                control={
                  <Switch
                    checked={aiReviewBlock}
                    onChange={(e) => setAiReviewBlock(e.target.checked)}
                    disabled={!aiReviewEnabled}
                    inputProps={{ 'aria-label': 'Important 自动打回' }}
                  />
                }
                label="Important 自动打回（最多 2 轮）"
              />
              <TextField
                label="track:fast 白名单 label"
                helperText="逗号分隔，不区分大小写。只有带这些 label 的 Issue 可以跳过文档直接进入实现。"
                value={fastTrackLabels}
                onChange={(e) => setFastTrackLabels(e.target.value)}
                fullWidth
                inputProps={{ maxLength: 500 }}
              />
            </Box>
            <Box sx={{ display: 'flex', justifyContent: 'flex-end', mt: 3 }}>
              <Button
                variant="contained"
                onClick={handleTestingConfigSave}
                disabled={!testingConfigChanged || testingConfigSaving}
                startIcon={testingConfigSaving ? <CircularProgress size={16} color="inherit" /> : undefined}
              >
                保存
              </Button>
            </Box>
          </TabPanel>

          {/* Tab 5: Related Repositories */}
          <TabPanel value={tab} index={4}>
            <ProjectReposEditor
              projectId={projectId}
              primaryGitUrl={project.git_url}
              isCreator={currentUserId !== undefined && currentUserId === project.created_by}
            />
          </TabPanel>

          {/* Tab 6: Document templates */}
          <TabPanel value={tab} index={5}>
            {tab === 5 && <DocTemplatesEditor projectId={projectId} />}
          </TabPanel>

          {/* Tab 7: Danger Zone */}
          {/* Tab 7: Signal ingestion */}
          <TabPanel value={tab} index={6}>
            {tab === 6 && <SignalKeysEditor projectId={projectId} />}
          </TabPanel>

          {/* Tab 8: Requirement flow (harness refactor §5.1, §6.1) */}
          <TabPanel value={tab} index={7}>
            {tab === 7 && (
              <HarnessSettingsEditor
                projectId={projectId}
                canEdit={project.my_role === 'owner' || project.my_role === 'admin'}
              />
            )}
          </TabPanel>

          <TabPanel value={tab} index={8}>
            <Box
              sx={{
                p: 3,
                border: '1px solid',
                borderColor: 'error.light',
                borderRadius: '8px',
              }}
            >
              <Typography variant="subtitle1" color="error.main" sx={{ mb: 1, fontWeight: 600 }}>
                删除项目
              </Typography>
              <Typography variant="body2" color="text.secondary" sx={{ mb: 2 }}>
                删除项目将永久移除所有关联数据（成员关系、配置等），此操作不可撤销。
                服务必须处于停止状态才能删除。
              </Typography>
              <Button
                variant="contained"
                color="error"
                onClick={() => setDeleteOpen(true)}
              >
                删除此项目
              </Button>
            </Box>
          </TabPanel>
        </CardContent>
      </Card>

      {/* Reset Workflow Confirm */}
      <ConfirmDialog
        open={resetConfirmOpen}
        title="重置工作流"
        message="确定要将 WORKFLOW.md 重置为默认模板吗？自定义内容将被清除，此操作不可撤销。"
        confirmText="确认重置"
        confirmColor="error"
        icon={<WarningAmber sx={{ fontSize: 48, color: 'warning.main' }} />}
        onConfirm={handleWorkflowReset}
        onCancel={() => setResetConfirmOpen(false)}
      />

      {/* Delete Project Confirm */}
      <ConfirmDialog
        open={deleteOpen}
        title="删除项目"
        message={
          <>
            确定要删除项目 "{project.name}" 吗？
            <br />
            <Typography variant="body2" color="text.secondary" sx={{ mt: 1 }}>
              此操作不可撤销，所有关联数据将被永久删除。
            </Typography>
          </>
        }
        confirmText="确认删除"
        confirmColor="error"
        icon={<WarningAmber sx={{ fontSize: 48, color: 'warning.main' }} />}
        loading={deleteLoading}
        onConfirm={handleDelete}
        onCancel={() => setDeleteOpen(false)}
      />

      {/* Snackbar */}
      <Snackbar
        open={snack.open}
        autoHideDuration={snack.severity === 'error' ? 6000 : 4000}
        onClose={() => setSnack((s) => ({ ...s, open: false }))}
        anchorOrigin={{ vertical: 'bottom', horizontal: 'center' }}
      >
        <Alert
          severity={snack.severity}
          onClose={() => setSnack((s) => ({ ...s, open: false }))}
          variant="filled"
          sx={{ borderRadius: '4px' }}
        >
          {snack.message}
        </Alert>
      </Snackbar>
    </Box>
  );
}

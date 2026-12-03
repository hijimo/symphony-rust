# 组织规则仓库模板

把本目录复制为一个独立仓库，在 Symphony 的管理员"组织规则"页填写它的地址即可启用。设计见 `docs/方案/harness-runner-refactor-design.md` 第 7 章和 9.4 节。

Symphony 定期同步这个仓库，把要用的版本逐个文件导出（不 checkout、不执行仓库中的任何东西）。每次派发前，Symphony 把其中的内容写进 harness 的 workspace：

| 路径 | 写到 workspace 的哪里 | 作用 |
|---|---|---|
| `AGENTS.md` | `.kiro/steering/symphony-org.md` 中"组织规则"一节 | 全组织的协作规范：workpad、spec 和 plan 的做法、Task 拆分、集成分支、测试先行与验证、提交和同步、架构文档维护、编码约定 |
| `fallback/AGENTS.md` | `.kiro/steering/symphony-fallback.md` | 仓库默认分支上还没有 `AGENTS.md` 时代替仓库层规则。Symphony 在末尾附上没有 AGENTS.md 的仓库和项目设置中的验证命令 |
| `templates/intent.md`、`templates/defect.md` | — | 需求和缺陷的 issue 描述模板，web-platform 起草 intent 时使用 |
| `templates/spec.md`、`templates/architecture.md`、`templates/adr.md` | `.symphony/org/templates/` | spec 评论、架构文档、ADR 的模板 |
| `skills/<name>/` | `.kiro/skills/symphony-org-<name>/` | 组织 skill：`project-onboarding`（项目接入）、`architecture-audit`（每月巡检）、`security-policy` |
| `REVIEW.md`、`config.toml`、`evals/`、CI 文件 | — | 旧的 Codex 流程使用，新流程不读取 |

- **不能覆盖的部分**：父 Issue 的状态 label、`symphony/*` label、`symphony:*` 标记格式、`Symphony-Test` trailer、迁移权限和安全规则随 Symphony 发布，写在 `symphony-org.md` 的前两节，这个仓库只能追加规则。
- 仓库自己的 `AGENTS.md` 可以调整 `AGENTS.md` 中的协作规范，不能放宽安全要求。
- 没有启用组织规则仓库，或某个文件不存在时，Symphony 使用随版本发布的同名默认文件（就是本模板）。

同步时会拒绝：符号链接、子模块、单文件超过 1 MB 或总量超过 20 MB、`auth.json` / `.env` / `*.pem` / `*.key` 等凭据文件、内容疑似包含 token 的文件。拒绝时继续使用上一次成功的版本。

## 修改规则

- 规则用中文写，一条规则说清楚一件事，写明在什么情况下做什么。
- 改动会影响所有项目的下一次运行。先在一个测试项目上锁定新版本（项目设置中的"组织规则版本"），跑通一个需求后再让其他项目跟随。
- 新增 skill 时，在 `AGENTS.md` 中写明什么情况下读哪个 `.kiro/skills/symphony-org-<name>/SKILL.md`。kiro-cli v3 在 ACP 模式下不会自动发现 workspace 中的 skill（实测），只会按规则中的路径去读。

## eval（旧流程）

`evals/` 和 CI 文件为旧的 Codex 文档起草流程而设，随旧流程一起移除。

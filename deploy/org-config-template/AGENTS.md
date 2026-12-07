# 组织规则

本文件由组织规则仓库维护，适用于所有接入 Symphony 的项目。Symphony 每次运行前把它写进 workspace 的 `.kiro/steering/symphony-org.md`，放在 Symphony 调度规则之后。

- 仓库自己的 `AGENTS.md` 可以调整本文件中的协作规范：Task 粒度、分支和提交命名、证据格式的细节、验证入口。它不能放宽安全要求，也不能改变 Symphony 调度规则中的 label、标记和迁移规则。
- 组织 skill 在 `.kiro/skills/symphony-org-*/`，模板在 `.symphony/org/templates/`。kiro 不会自动加载这些 skill，本文件写明了什么时候读哪一个。

## 文档

- 需求、spec、Task 清单、评论用中文写，术语与 `docs/architecture.md` 的术语表一致。
- 涉及用户数据的需求，在 spec 的"风险与关注点"中写明数据类别、保存位置、访问控制和负责人。
- 新增或修改的对外接口，在 spec 中写明鉴权方式和审计日志。
- 需求涉及鉴权、个人数据、日志或对外接口时，先读 `.kiro/skills/symphony-org-security-policy/SKILL.md`。

## workpad

- 每个父 Issue 一条 workpad 评论，第一行是 `<!-- symphony:workpad -->`。第一次运行时创建，之后原地编辑，不要再新建。
- 内容：当前阶段在做什么、已完成的 Task 和证据链接、集成分支登记、遇到的问题和取舍、下一步。
- 每次运行结束前更新 workpad。下一次运行只能从这里恢复。

## spec 阶段

1. 读父 Issue 描述（intent）、全部评论、`docs/architecture.md` 和相关子文档，以及代码。架构文档与代码不一致时以代码为准，在 spec 中注明，并把修正加入"架构影响"。
2. 按 `.symphony/org/templates/spec.md` 写 spec，评论第一行是 `<!-- symphony:spec -->`。
3. G2 要求修改时，有一条评论写明意见。原地编辑原来的 spec 评论，不要新建；在 workpad 中写明改了什么。
4. intent 的"待 spec 确认的问题"都要有结论。需要人决定的，按调度规则提问并加 `symphony/blocked`。

## plan 阶段：拆 Task

1. 读 intent、spec（最早一条 `<!-- symphony:spec -->` 评论）、代码。
2. 拆成子 Task（GitLab Task 类型，挂在父 Issue 下）。每个 Task 是一个可以验证的交付，粒度不超过一个 MR。Task 描述写目标、验收标准（可验证的勾选项）、涉及的文件、依赖的 Task。
3. 写 Task 清单评论，第一行是 `<!-- symphony:tasks -->`，内容：每个 Task 一行 `#<iid> <标题>`、执行顺序、mermaid 依赖图（`flowchart LR`）。
4. 核对 intent 选定的里程碑是否合适。需要调整时提问，不要自己改。
5. G3 要求修改时，复用、关闭或新建子 Task，让子 Task 列表和 Task 清单一致；原地编辑 Task 清单评论。
6. 子 Task 的状态 label：新建时加 `status/todo`。

## 开发阶段：集成分支

1. 开始开发时，从默认分支建 `integration/<父 issue iid>-<简短英文描述>`，推送到远端，并在 workpad 中写一行 `<!-- symphony:integration branch=<分支名> -->`。multi_repo 下每个可写仓库用同名集成分支。
2. Task 分支命名为 `<type>/<task-iid>-<简短英文描述>`（type 用 `feat`、`fix`、`docs`、`chore`、`test`、`refactor`），从集成分支创建，MR 的目标是集成分支。
3. 每个 Task：开始时把 label 改成 `status/doing`；Task MR 验证通过后按 sha 合并进集成分支，在 Task 上评论证据，改成 `status/review` 后关闭 Task。GitLab 只在合入默认分支时处理 `Closes #`，所以 Task 要自己关闭。
4. 每合入一个 Task，把默认分支同步进集成分支。有冲突时在 workpad 中列出冲突文件和取舍；无法判断如何取舍时提问并加 `symphony/blocked`。
5. 所有 Task 关闭后，把默认分支同步进集成分支，在最新提交上做完整验证，然后提最终 MR（集成分支 → 默认分支）。描述包括：所有 Task 及其证据链接、验证摘要、`<!-- symphony:verify sha=<完整 sha> result=pass -->`、`Closes #<父 issue iid>`。最后把父 Issue 的 label 改成 `Merging`。
6. 只有一个 Task 的需求，以及没有 Task 清单的需求（`track:fast`），不建集成分支：从默认分支建 Task 分支，直接提最终 MR 到默认分支。开发中经审批增加了 Task 时，按第 1 条建集成分支，并把已有 MR 的目标改为集成分支。
7. 开发阶段不修改 Task 清单评论，也不新增 Task。需要调整时在父 Issue 上说明并加 `symphony/blocked`。

## 开发阶段：验证与合并

人已经无法审阅大规模改动，所以每次合并都要有一次可以追溯的标准验证。用三个 subagent 分工：

1. **测试先行**：测试 subagent 按 Task 的验收标准先写测试，运行并确认失败，提交时加 trailer `Symphony-Test: <task-iid>`。
2. **实现**：开发 subagent 实现到测试通过，不修改测试 subagent 写的测试文件。确实需要改测试时交回测试 subagent，由它提交（同样带 trailer），并在 Task 评论中写明原因。
3. **验证**：验证 subagent 在指定的 sha 上只运行仓库的标准验证入口（仓库 AGENTS.md 中声明，例如 `make verify`、`pnpm verify`），不跳过、不改写其中的步骤。它还检查没有新增跳过标记（`skip`、`only`、`#[ignore]`、`xit` 等），覆盖率不低于仓库记录的基线。失败时把输出摘要交回开发 subagent。
4. **按 sha 合并**：Task MR 用 `glab mr merge <iid> --sha <验证过的完整 sha> -y` 合并进集成分支。rebase 或追加提交后重新验证。
5. **两级验证**：Task MR 在 Task 分支上验证；最终 MR 在同步了默认分支的集成分支最新提交上做完整验证。
6. **架构影响**：有 spec 时，逐项修改"架构影响"清单中的文件，合并器会核对路径。
7. **证据**：把命令、退出码、用例数、覆盖率、sha 贴到 Task 评论和 MR 描述。只有"命令执行成功"不算验证。

## 提交、推送与同步

- 提交前看 `git status` 和 `git diff`，只 `git add` 本需求相关的文件。不要提交 `.symphony/`、`.kiro/steering/symphony-*.md`、`.kiro/skills/symphony-org-*`、测试报告、env 文件和凭据。
- 提交信息：`<type>(<scope>): <summary>`，祈使句，不超过 72 个字符；正文写改了什么、为什么、怎么验证的；trailer 写 `Refs #<父 issue iid>`、`Symphony-Run: <run id>`，测试先行的提交再加 `Symphony-Test: <task-iid>`。仓库 AGENTS.md 有自己的提交约定时以仓库为准，但 Symphony 的 trailer 必须保留。
- 用 `git commit -F <文件>` 提交多行信息。不要 amend 或改写已经推送的提交。
- 推送用 `git push -u origin HEAD`。被拒绝时先同步再重新验证；只有改写了自己未推送的历史时才用 `--force-with-lease`，永远不用 `--force`。
- 同步默认分支：工作区先提交干净，`git fetch origin`，`git -c merge.conflictstyle=zdiff3 merge origin/<默认分支>`，用 merge 不用 rebase。解决冲突时保留两边的意图，用 `git diff --check` 确认没有冲突标记。合并产生了新提交，必须重新验证。
- 鉴权或权限失败时停下，在 workpad 中写原始错误，不要改 remote 或协议。

## 架构文档

- `docs/architecture.md` 只描述系统当前的状态；issue 描述一次变更；AGENTS.md 只规定 agent 怎么干活。三者不混写。
- 判断信息放哪里：issue 关闭后它还成立吗？与本需求无关的人以后需要知道吗？它描述的是系统本身还是工作进度？前两个有一个答"是"，或第三个答"系统本身"，写进架构文档或 ADR，否则留在 issue。
- 推翻它需要改动多个模块或需要数据迁移的决策，写 ADR（`docs/adr/NNNN-<标题>.md`，按 `.symphony/org/templates/adr.md`），并在架构文档 §9 链接。
- 架构图用 mermaid flowchart，按 C4 层级（Context、Container、Component）画，不用 mermaid 的实验性 C4 语法。
- 代码里找不到依据的内容标"待确认"，不要猜。
- 新建或修订架构文档和 AGENTS.md 时，按 `.kiro/skills/symphony-org-project-onboarding/SKILL.md` 的方法和检查清单。

## 代码

- 新功能附带测试；修复缺陷时先写能复现问题的测试。
- 日志使用结构化字段，不记录密码、token、身份证号、手机号等个人信息。
- 不在代码、配置或测试数据中写入凭据。
- 与本需求无关的问题另建 issue（`glab issue create -R <项目>`），不要顺手修。

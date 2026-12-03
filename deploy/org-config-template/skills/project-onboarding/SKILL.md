---
name: project-onboarding
description:
  Draft docs/architecture.md and AGENTS.md for a repository that is being
  onboarded to Symphony (issues labelled symphony/onboarding), and check them
  against the organization's architecture-document checklist.
---

# 项目接入：起草架构文档和 AGENTS.md

用于带 `symphony/onboarding` 的 issue。目标是在一个 MR 中给仓库加上（或修订）`docs/architecture.md` 和 `AGENTS.md`。这个 MR 触及 `AGENTS.md`，合并前会进入 Merge Review，由人确认。合入之前，Symphony 用默认规则代替仓库的 AGENTS.md。

## 1. 先读代码，再写

按下面的来源推出各章节。**代码里找不到依据的内容标"待确认"，不要猜测**，Merge Review 时由人补充。

| 章节 | 从哪里推出 |
|---|---|
| §1 引言与目标 | README、包描述、已有文档；质量目标没有依据时全部标"待确认" |
| §2 约束 | 语言和运行时版本、部署配置、依赖的平台 |
| §3 上下文与范围（C4 L1） | README、部署配置（Dockerfile、compose、k8s、CI）、外部依赖（HTTP 客户端、数据库、消息队列的配置） |
| §5 构建块视图（C4 L2） | 包、模块、服务的目录结构；对外接口从路由、API 定义、消息 topic 推出 |
| §8 横切概念 | 鉴权中间件、数据模型、日志和错误处理代码 |
| §9 架构决策 | 已有的 `docs/adr/`；没有时写"暂无 ADR" |
| §11 风险与技术债 | TODO/FIXME、已知 issue、缺少测试的模块；没有依据的标"待确认" |
| §12 术语表 | 代码和文档中反复出现的领域词 |

按 `.symphony/org/templates/architecture.md` 的结构写，可选章节（§4、§6、§7、§10）有内容才写。

## 2. AGENTS.md 写什么

只规定 agent 怎么在这个仓库干活，不写架构：

- 构建、测试、lint 命令，以及**一个标准验证入口**（例如 `make verify`、`pnpm verify`）。仓库没有统一入口时，在 AGENTS.md 中定义它要运行的命令序列，不要新增脚本，除非 issue 要求。
- 覆盖率基线（如果仓库有覆盖率配置）。
- 目录约定、代码风格、测试写法。
- 项目特有的规则（例如不允许访问的环境、需要人确认的操作）。

不要写与 Symphony 调度规则冲突的内容：父 Issue 的状态 label、`symphony/*` label、`symphony:*` 标记、`Symphony-Test` trailer、只读阶段的约束都由 Symphony 规定。仓库已有 AGENTS.md 时，在保留原意的前提下修订，并在 MR 描述中列出删改了哪些与调度规则冲突的条目。

## 3. 合规检查清单

提 MR 前逐项检查，结果贴进 MR 描述：

- [ ] 必选章节齐全：§1、§2、§3、§5、§8、§11、§12；§9 链接到 `docs/adr/` 或写明暂无。
- [ ] `docs/architecture.md` 在 300 到 500 行之间（项目很小时可以更短，在 MR 描述中说明）；细节设计拆成子文档并在 §5 链接。
- [ ] 每张架构图都是 mermaid flowchart，并且是 C4 的某一层（Context、Container、Component），图的标题或前一句写明层级。
- [ ] 没有依据的内容都标了"待确认"。
- [ ] §9 链接的 ADR 文件都存在。
- [ ] 里程碑和路线图没有写进架构文档。
- [ ] AGENTS.md 中有标准验证入口，并且在本 MR 的最新提交上运行过，输出摘要贴进 MR 描述。

## 4. 交付

这类 issue 没有 spec 和 Task 清单，按组织规则中"没有 Task 清单的需求"处理：从默认分支建 `docs/<iid>-onboarding` 分支，提最终 MR 到默认分支，描述中写验证证据块和 `Closes #<iid>`，然后把 label 改成 `Merging`。

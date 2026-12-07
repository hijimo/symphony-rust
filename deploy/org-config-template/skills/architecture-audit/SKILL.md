---
name: architecture-audit
description:
  Monthly check of docs/architecture.md against the code (issues labelled
  symphony/arch-audit); fix what drifted and list what needs a person.
---

# 每月巡检：对照代码修正架构文档

用于带 `symphony/arch-audit` 的 issue。架构文档只描述系统当前的状态，这次巡检把它拉回到与默认分支上的代码一致。

## 步骤

1. 读 `docs/architecture.md`、§5 链接的子文档和 `docs/adr/`。
2. 逐章对照代码（推导方法同 `.kiro/skills/symphony-org-project-onboarding/SKILL.md` 第 1 节）：
   - §3、§5：模块、服务、对外接口是否还存在，有没有新增的没写进去；
   - §8：鉴权、数据模型、日志的实现是否变了；
   - §11：已解决的风险和技术债删掉，新发现的加上；
   - §12：新出现的领域词补进术语表。
3. 能从代码确认的偏差直接修正；无法确认的标"待确认"，并在 MR 描述中列出，由人判断。
4. 按项目接入 skill 第 3 节的合规检查清单检查，结果贴进 MR 描述。
5. 只改文档（`docs/architecture.md`、子文档、ADR 的状态）。发现代码问题时另建 issue，不在这次修。

## 交付

没有 spec 和 Task 清单，按组织规则中"没有 Task 清单的需求"处理：从默认分支建 `docs/<iid>-arch-audit` 分支，提最终 MR 到默认分支，描述中写改了哪些章节、合规检查结果、验证证据块和 `Closes #<iid>`，然后把 label 改成 `Merging`。没有任何偏差时，在 issue 上评论检查结果，仍然提一个只更新"最后核对日期"的 MR。

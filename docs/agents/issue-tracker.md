# Issue tracker：GitHub

本仓库的 Issue 和 PRD 存储在 GitHub Issues 中。所有操作均使用 `gh` CLI。

## 操作约定

- **创建 Issue**：`gh issue create --title "..." --body "..."`。多行正文使用 heredoc。
- **读取 Issue**：`gh issue view <number> --comments`，同时获取标签，并使用 `jq` 过滤评论。
- **列出 Issue**：`gh issue list --state open --json number,title,body,labels,comments --jq '[.[] | {number, title, body, labels: [.labels[].name], comments: [.comments[].body]}]'`，根据需要添加 `--label` 和 `--state` 过滤条件。
- **评论 Issue**：`gh issue comment <number> --body "..."`
- **添加或移除标签**：`gh issue edit <number> --add-label "..."` / `--remove-label "..."`
- **关闭 Issue**：`gh issue close <number> --comment "..."`

仓库信息从 `git remote -v` 推断。在 Git 仓库目录内执行时，`gh` 会自动完成该推断。

## 将 Pull Request 作为 triage 请求入口

**PRs as a request surface: no.**

当前不将 Pull Request 作为 triage 请求入口。如果本仓库需要把外部 PR 视为功能请求，可将上面的值修改为 `yes`，`/triage` 会读取该标志。

当值设置为 `yes` 时，PR 使用与 Issue 相同的标签和状态流转，并使用对应的 `gh pr` 命令：

- **读取 PR**：使用 `gh pr view <number> --comments` 查看内容和评论，使用 `gh pr diff <number>` 查看差异。
- **列出待 triage 的外部 PR**：执行 `gh pr list --state open --json number,title,body,labels,author,authorAssociation,comments`，仅保留 `authorAssociation` 为 `CONTRIBUTOR`、`FIRST_TIME_CONTRIBUTOR` 或 `NONE` 的记录，排除 `OWNER`、`MEMBER` 和 `COLLABORATOR`。
- **评论、添加标签或关闭 PR**：使用 `gh pr comment`、`gh pr edit --add-label`、`gh pr edit --remove-label` 和 `gh pr close`。

GitHub 的 Issue 和 PR 共用编号空间，因此 `#42` 可能是 Issue，也可能是 PR。应先执行 `gh pr view 42`，失败后再执行 `gh issue view 42`。

## 当 skill 要求“发布到 issue tracker”时

创建一个 GitHub Issue。

## 当 skill 要求“获取相关 ticket”时

执行 `gh issue view <number> --comments`。

## Wayfinding 操作

供 `/wayfinder` 使用。一个 **map** 对应一个主 Issue，其 **child ticket** 对应关联的子 Issue。

- **Map**：创建一个带有 `wayfinder:map` 标签的主 Issue，用于保存 Notes、Decisions-so-far 和 Fog。使用 `gh issue create --label wayfinder:map`。
- **Child ticket**：通过 GitHub sub-issues API，将子 Issue 关联到 map。若仓库未启用 sub-issues，则把子 Issue 添加到 map 正文的任务列表中，并在子 Issue 正文顶部添加 `Part of #<map>`。标签使用 `wayfinder:<type>`，其中类型为 `research`、`prototype`、`grilling` 或 `task`。ticket 被领取后，将其分配给负责推进的开发者。
- **阻塞关系**：优先使用 GitHub 原生 Issue dependencies，以便在 UI 中展示依赖关系。通过 `gh api --method POST repos/<owner>/<repo>/issues/<child>/dependencies/blocked_by -F issue_id=<blocker-db-id>` 添加依赖边。其中 `<blocker-db-id>` 必须是阻塞 Issue 的数字数据库 ID，可通过 `gh api repos/<owner>/<repo>/issues/<n> --jq .id` 获取，不能使用 `#number` 或 `node_id`。GitHub 通过 `issue_dependencies_summary.blocked_by` 返回仍处于打开状态的阻塞项。若依赖功能不可用，则在 child ticket 正文顶部添加 `Blocked by: #<n>, #<n>`。所有 blocker 关闭后，ticket 才算解除阻塞。
- **Frontier 查询**：列出 map 下所有打开的 child ticket，排除仍有打开 blocker 或已经有 assignee 的 ticket，然后按照 map 中的顺序选择第一个。
- **领取任务**：执行 `gh issue edit <n> --add-assignee @me`。这是当前会话的第一次写操作。
- **完成任务**：先执行 `gh issue comment <n> --body "<answer>"` 写入结果，再执行 `gh issue close <n>` 关闭 ticket，最后把上下文指针（gist 及链接）追加到 map 的 Decisions-so-far 中。

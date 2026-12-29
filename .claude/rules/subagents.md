# Sub-agent Delegation Rules

Sub-agents keep the main context clean, but "use zero-context sub-agents for discrete work" is not a sufficient brief. A sub-agent starts with nothing: it does not inherit these rules, the memory protocol, or the vault constraints unless the brief states them. Every delegation prompt must carry the contract below.

## Start cold, never resume bloated

- Prefer a fresh zero-context agent pointed at mempalace and the key files over resuming an earlier agent. A resumed agent drags its whole history with it (contexts of several hundred thousand tokens have been observed), which defeats the purpose of delegating.
- Resume an agent only when its context is small and the follow-up is a direct continuation of the same narrow task.
- Hand over state through durable stores, not through context: the governing SAFe story id, the relevant `docs/` sections, the files to read, a mempalace search term or drawer to start from, and the exact definition of done.
- One discrete outcome per agent. Split work that has more than one.

## Mandatory clauses in every brief

1. **Orient first.** Run `mempalace_status` and `mempalace_search` on the task topic (agent `"claude-contextos"`), then read only the files named in the brief.
2. **Persist as you go.** Record findings, learnings, decisions with rationale, and progress state in mempalace during the work, not only at the end: `mempalace_check_duplicate` then `mempalace_add_drawer` for decisions, `mempalace_kg_add` for discrete facts, `mempalace_kg_invalidate` for superseded facts (never delete). Finish with one `mempalace_diary_write`. The next cold agent will rely on this, so state what is done, what remains, and where it stands.
3. **ContextOS only through MCP.** Never read or write a ContextOS vault through the filesystem (no `cat`, `ls`, `rg`, `Edit`, `Write`, or shell redirection against a vault path). Use the `mcp__contextos__*` tools: for example `base_record_create` for tasks and decisions, `fs_attach_file` to read full file content, `fs_read_text_file` for short reads (it truncates at 5 kB), `fs_write_file` and `fs_edit_file` for notes. Record ids (such as the `Q` and `D` prefixed keys in the decisions base) are assigned by `base_record_create`; never invent one, and read the id from the tool result.
4. **Repository rules still bind.** Read `AGENTS.md` and `.claude/rules/00-index.md`, apply the rule files the task routes to, and never weaken the quality gate. Do not commit, push, or rewrite history; return the diff.
5. **Report faithfully.** Return what was done, what was verified and how, what was skipped and why, and any conflict between authoritative sources. Never claim a check passed unless it ran and succeeded.

## Brief template

```text
Task: <one discrete outcome>
Governing story: <E#.C#.F#.S#>; spec: <docs section>
Start here: mempalace_search "<topic>" (agent claude-contextos); files: <paths>
Do: <scope> | Do not: <exclusions>
Done when: <observable criteria, gate commands to run>
Rules: persist findings and progress to mempalace as you go and write a diary entry at the end.
ContextOS: MCP tools only, never the filesystem (base_record_create, fs_attach_file, and so on).
Return: summary, evidence, skipped checks, open questions. No commits.
```

## Review agents

`code-reviewer` and `spec-reviewer` are read-only and carry their own lens. They still need the story id, the diff or section to review, and a reminder to report conflicts rather than resolve them.

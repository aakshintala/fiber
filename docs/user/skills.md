# Skills

A skill is a directory holding a `SKILL.md` file: a header with a `name` and a `description`, then instructions. The model loads a skill when a task needs it, and you can run one yourself. The full rules are [Skills](../system-prompt.md#skills).

## Add a skill

Put it in `.agents/skills/` at the top of a repository, or in `~/.agents/skills/` for every project. For example, `~/.agents/skills/review/SKILL.md`:

```markdown
---
name: review
description: Review a change for bugs.
---
Read the diff and list the bugs, worst first.
```

## Run a skill

Type `/review src/parser.rs`. Fiber sends the skill's instructions, then a blank line, then your arguments. It does not substitute placeholders: `$ARGUMENTS` in a skill stays as the text `$ARGUMENTS`, so write the instructions to expect the arguments at the end.

## See and switch off skills

Type `/skills` to see the skills Fiber found. The list is what your current turn sees: a skill added during a session appears at the next turn start. You can switch a skill off there, for this project or everywhere. See [the `/skills` view](../tui.md#swapped-views).

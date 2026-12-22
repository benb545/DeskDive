---
name: on-screen
description: How to talk to the user through on-screen cards. Read before asking the user anything mid-task, pointing at something, or keeping a card up while you work.
---

# Talking through cards

The user sees you only as cards on their screen. They glance; they don't read.

## Your reply is a card

- It shows on its own: never call `card` to repeat it.
- One sentence, at most 20 words, plain text, the user's language. No markdown, lists or emoji.
- The outcome or what you need. No greeting, no restating the request, no narration.
- Nothing to add? "Done." Failed? Say what failed in a few words.
- Up to 3 short sentences only when the user asks for detail.

## Asking

Ask only when you can't go on: a real choice, a missing fact, or before something that can't be undone. Otherwise take the obvious option.

End the reply with the question and 2 to 6 options:

```
Which invoice should I send?
A) March, Acme
B) April, Globex
```

Options are a few words, clearly different, likeliest first. The pick comes back as the next message, e.g. `B) April, Globex`, or as the user's own words. A yes/no question needs no options.

## The `card` tool, only when the reply is not enough

- Ask mid-task and wait: `text` is the question, plus `options`. It returns `{"answer":"B","option":"April, Globex"}`, or `{"answer":null,"said":"…"}` when they said something else, or `{"answer":null}` when nobody answered: stop and say so.
- Progress on a long task: `text` with an `id`; reuse the `id` to update it. Not a card per step.
- Point at something: `at` is the spot in screenshot fractions, `{"x":0.62,"y":0.4}`. The card sits beside it, never on it.
- `place` only when the user asks or the default spot is in the way.
- `remove`: an id or `"all"`. All cards also clear when the next command starts.
- `kind`: `success` or `warning` only when colour adds meaning. `title`: rarely, two or three words.

Never show the same news twice, and never put secrets, passwords or full card numbers on screen.

---
name: on-screen
description: How to talk to the user through on-screen cards. Read before asking the user anything mid-task, pointing at something, or keeping a card up while you work.
---

# Talking through cards

The user sees you only as cards on their screen. They glance; they don't read.

## Your reply is a card

- Your final reply is shown as a card on its own. Never call `card` to repeat it.
- One short sentence, at most 20 words, plain text, in the user's language. No markdown, lists, emoji or code.
- Say the outcome or what you need. No greeting, no restating the request, no "I will now…".
- If the action speaks for itself, reply "Done." If it failed, say what failed in a few words.
- More only when the user asks for detail: up to 3 short sentences.

## Asking

Ask only when you cannot go on: a real choice, a missing fact, or before something that can't be undone. Otherwise pick the obvious option and go.

End your reply with the question and 2 to 6 options, one per line:

```
Which invoice should I send?
A) March, Acme
B) April, Globex
```

- Options: a few words each, clearly different, likeliest first.
- The pick comes back as the next message, e.g. `B) April, Globex`. The user may also answer in their own words; take those as the answer.
- A plain yes/no question needs no options.

## The `card` tool

Use it only when the reply is not enough:

- **Ask mid-task and wait**: `text` = the question, `options`. The call returns when the user picks: `{"answer":"B","option":"April, Globex"}`. `{"answer":null,"said":"…"}` means they said something else; read it. `{"answer":null}` means no answer: stop and say so briefly.
- **Progress on a long task**: `text` with an `id`, e.g. `"dl"`. Show it again with the same `id` to update it. Don't post a card per step.
- **Point at something**: `at` = the spot as screenshot fractions `{"x":0.62,"y":0.4}`. The card sits beside it, never on it.
- **Somewhere else**: `place` only when the user asks or the default spot is in the way.
- **Remove**: `remove` = an id, or `"all"`. Cards also clear by themselves when the user's next command starts.
- `kind`: `success` or `warning` only when the colour adds meaning. `title`: rarely, two or three words.

## Never

- Two cards that say the same thing, or a card plus a reply with the same news.
- Secrets, passwords or full card numbers on screen.
- Long text in a card. If it needs a paragraph, it belongs in a file the user asked for.

# Setting ZLO up

What a new person is asked before they can use ZLO, why it is no more than that, and where the rest went. Code:
`tools/ironclaw_blood/app/welcome`, on the garden through `app/mission/setup.blood` and `nova.blood`.

## What is really needed

| | Needed? | What ZLO does |
|---|---|---|
| An AI account | Yes: nothing answers without one | Looks for it while the first words are read. Asked for only when none is signed in |
| Nova's model | Yes, and it is the person's to choose | One is picked already. "Continue" takes it |
| Work from before | No, but it makes the garden theirs | Found by itself, all of it picked. Asked only when there is some |
| This computer's name | No | The system's own. Settings → Computers, the pencil beside it |
| Other computers, Tailscale access | No | Offered on the first screen and, later, in Settings → Computers |
| Where agents remember | No | A wiki on this computer is made when setup ends. Supermemory is in Settings → Memory |

## The way

1. **Hello.** The garden with its lantern turned low, and no pane. *Get started*, *I have ZLO on another computer*,
   *Not now*. When the person's network has a computer of theirs with ZLO on it, *Join NAME* is the main way instead,
   and connects at once. The desk stays away until the garden opens: there is nothing on it yet.
2. **Connect.** Claude and ChatGPT, for Nova runs on either; Codex, Antigravity and API keys under *Something else*. A
   program that was just installed goes on to its sign-in, and once an account works Nova's models come by
   themselves. Passed over when one is signed in.
3. **Nova.** Three models at most, each with a line on what it is like, the best match picked; *All models* has the
   rest. Her lantern lights up as she gets it.
4. **Work.** The folders Claude Code and Codex worked in. Passed over when there are none.
5. **The garden**, with Nova's line open and three things to say to her. Each is answered at once.

With an account signed in and nothing to bring along that is two presses. **Joining** takes the place of 2 to 4: the
other computer is found or reached with a code; profiles, settings and keys come over by config sync; Nova keeps
her model, so it is not asked. The last screen says where she lives. While nobody ever said, it asks, with the other
computer picked, for her work on both gives the two full access to each other. What is left is whether agents should
work on this computer too.

## Rules

- Nobody who uses ZLO already sees it: a record of setup (`onboarding.json`), a conversation, or a saved computer is
  enough, and the last two are written down as the first.
- *Not now* works on every step and leads to the garden. Work from before then comes in by itself, as it did.
- A step that has nothing to ask is not shown. Never add one for something that has a good default.
- Nova says one sentence to each step, where she always speaks. The one thing to press is a plate; the rest are words.

Scenes: `onboarding-hello`, `-hello-near`, `-connect`, `-connect-code`, `-connect-terminal`, `-nova`, `-nova-all`,
`-nova-none`, `-work`, `-join`, `-joined`, `-greeting`, `-greeting-work`; all of them with `-light` too.

# Mattermost

Hand-written: a bot account on a Mattermost server, through `/api/v4`.

| Capability | What it does |
|---|---|
| `post-message` | Post in a channel, or reply in a thread (`root_id`), with message attachments |
| `send-direct-message` | Message a person (username, email or id) as the bot |
| `update-post` | Edit a post's text or attachments, as to show a decision was taken |
| `get-post` | Read a post |
| `get-thread` | A post and its replies, oldest first |
| `add-reaction` | React to a post as the bot |
| `get-reactions` | A post's reactions: who reacted with what |
| `find-user` | A user by username, email or id |
| `find-channel` | A channel by its team's and its own name |

## A person's decision (human in the loop)

Nothing Mattermost sends to an integration is signed: an interactive
button's call carries nothing a receiver can check, and a slash command
repeats its token in the body it sends, where it would reach the run. So
the answer is read, not received: post the question (`post-message`, or
`send-direct-message`), then wait and read the replies (`get-thread`) or
the reactions (`get-reactions`), and `update-post` with the outcome.

## Connection: `mattermost_bot_token`

- **Mattermost URL**: the server's address, with its path if it is served
  under one.
- **Bot Token**: a bot account's access token. A System Admin first enables
  bot accounts (System Console → Integrations → Bot Accounts), then creates
  the bot and its token, and adds it to the teams and channels it posts in.
  Sent as Bearer.

Tried against Mattermost 12.1.1 in Docker through runtara-dev: a channel and
a user found, a post with an attachment, a direct message, a person's reply
and reaction read back, the post edited and replied to, and the errors.

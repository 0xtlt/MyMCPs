# Built-in Gmail MCP

MyMCPs ships a Gmail MCP of its own. It runs inside your instance, talks to the [Gmail API](https://developers.google.com/workspace/gmail/api/reference/rest), and signs in through an OAuth client that you create in your own Google Cloud project: the same kind of client as the [Google Ads](google-ads.md) and [Google Search Console](google-search-console.md) MCPs, so one client can serve them all.

With it an agent can search and read your mail. With write access, it can also write drafts, change labels, move messages to the Trash, and send mail.

Setup takes about ten minutes, or two if you already set up another Google MCP.

## Before you start

- **`APP_URL` must be set** to the public origin of your instance, for example `https://mcp.example.com`. Google sends your browser back to `APP_URL/mcps/oauth/callback`. For local development, `http://localhost:3333` works.
- **A Google account with Gmail.** An MCP reaches one account: add the MCP again for another one.
- **A Google Cloud project.**

## 1. Set up the Google Cloud project

If you already created an OAuth client for another Google MCP, only step 2 is new: enable the Gmail API in the same project, then go to [step 2](#2-add-the-mcp-in-mymcps).

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project or pick one.
2. Enable the **Gmail API** for it, from the [API library](https://console.cloud.google.com/apis/library/gmail.googleapis.com).
3. Set up the **OAuth consent screen**. In a Google Workspace organization, choose the user type **Internal**. Otherwise, choose **External**, then **publish it to production**: while it stays in **Testing**, Google ends every authorization after 7 days and you have to connect again each week. Google shows an "unverified app" warning for a published app it has not verified: for your own account you can continue past it.
4. Create an **OAuth client** of the type **Web application**, with this **Authorized redirect URI**:

   ```text
   https://mcp.example.com/mcps/oauth/callback
   ```

   Use your own `APP_URL`. MyMCPs shows the exact value, ready to copy, in the setup dialog.

5. Copy the **Client ID** and the **Client Secret**. Google only shows the secret when the client is created.

## 2. Add the MCP in MyMCPs

1. Open **MCPs**, select **Add MCP**, and choose **Gmail**.
2. Choose the **OAuth client** to sign in with. Google OAuth clients are saved once on the **Credentials** page and shared by the Google MCPs of the team: choose the one you have, or choose **Add another OAuth client** and paste its Client ID and Client Secret, which saves it there too. A team that has none yet gets these two fields directly.
3. Leave **Allow write access** unchecked for a read-only MCP, or check it to let agents draft, label, trash, and send. See [Permissions](#permissions).
4. Select **Add MCP**.

The MCP is saved as a draft until an account is connected.

## 3. Connect your Google account

1. The edit dialog opens with **Authorization required**. Select **Connect**.
2. Choose the Google account, and allow what Google lists.
3. Google returns you to MyMCPs, which exchanges the code for tokens and checks them by reading the profile of the account. The MCP status becomes **ready**.

Access tokens last an hour: MyMCPs renews them automatically.

## Permissions

The MCP is read-only unless you check **Allow write access** in its dialog: MyMCPs then only asks Google for the first permission below. With write access it asks for all four, and you can leave any of them unchecked on Google's consent screen. The tools that need an unchecked one are neither listed nor run.

| Permission of Google | Asked for         | Tools                                                                      |
| -------------------- | ----------------- | -------------------------------------------------------------------------- |
| `gmail.readonly`     | Always            | Profile, labels, messages, threads, and `get_attachment_link`              |
| `gmail.compose`      | With write access | Drafts, and `create_upload_link`                                           |
| `gmail.modify`       | With write access | Labels and the Trash. Google also lets it read, so it opens the read tools |
| `gmail.send`         | With write access | Sending, and `create_upload_link`. `send_draft` also needs `gmail.compose` or `gmail.modify` |

Keep `gmail.readonly` checked: MyMCPs needs it, `gmail.compose`, or `gmail.modify` to check the connection.

After turning write access on, select **Re-authorize** in the MCP's dialog and allow the new permissions; until then, these tools are refused. Turning it off takes effect at once, except for reading drafts, which changes nothing.

Mail is written by strangers, and may hold instructions meant for an agent that reads it. To review mail before it is sent, set `send_message` to **Asks** under [Tool approvals](tool-approvals.md): the approver sees the exact recipients, subject, and body of the call. A `send_draft` call only passes a `draft_id`, so **Asks** on it lets the approver allow or refuse the send, but does not show them what the draft says or who receives it, and the draft can still change after someone reads it, until it is sent. When what a message says must be reviewed, have agents send with `send_message` set to **Asks**, and set `send_draft` to **Asks** too and deny its calls; or leave `gmail.send` unchecked and send the drafts yourself in Gmail.

## Tools

Through the gateway, tool names are prefixed with the MCP's slug, such as `gmail__list_messages`.

| Tool                    | Does                                                                               |
| ----------------------- | ---------------------------------------------------------------------------------- |
| `get_profile`           | Returns the address of the account and how much it holds                           |
| `list_labels`           | Lists the labels, whose IDs the other tools take                                   |
| `list_messages`         | Lists or searches messages, with a summary of each                                 |
| `get_message`           | Reads a message: headers, text, and the name, type, size, and part of each attachment |
| `get_attachment_link`   | Returns a temporary link to download one attachment                                |
| `list_threads`          | Lists or searches threads                                                          |
| `get_thread`            | Reads the messages of a thread                                                     |
| `list_drafts`           | Lists or searches drafts                                                           |
| `get_draft`             | Reads a draft                                                                      |
| `create_upload_link`    | Returns a temporary link that takes one file to attach to a message                |
| `create_draft`          | Saves a draft                                                                      |
| `update_draft`          | Replaces the whole content of a draft                                              |
| `delete_draft`          | Deletes a draft permanently                                                        |
| `modify_message_labels` | Adds and removes labels of a message: to star, archive, or mark as read            |
| `modify_thread_labels`  | Does the same for every message of a thread                                        |
| `trash_message`         | Moves a message to the Trash                                                       |
| `untrash_message`       | Takes it back out                                                                  |
| `create_label`          | Creates a label                                                                    |
| `delete_label`          | Deletes a label, and keeps its messages                                            |
| `send_message`          | Sends a message                                                                    |
| `send_draft`            | Sends a draft                                                                      |

Searches use the syntax of [Gmail's search box](https://support.google.com/mail/answer/7190), such as `from:ada@example.com is:unread newer_than:7d`.

A message has a plain `text` and, optionally, an `html` version of it. To answer a message, pass its `thread_id`, its `rfc822_message_id` as `in_reply_to`, and its `references`, as `get_message` returns them, and its subject after `Re: `.

## Attachment links

`get_message` (and `get_thread`) lists the attachments of a message without downloading them. To get one, an agent calls `get_attachment_link` with the message's `message_id` and the attachment's `part`, and receives a temporary link to this instance that it can fetch itself or hand to you:

```text
https://mcp.example.com/files/12/eyJtZXNzYWdlX2lkIjoi…?signature=…
```

- **The link is the credential.** It needs no sign-in and no access token, so anyone who has it can download that one file until it expires (15 minutes by default, up to 60 minutes). It is signed with the instance's `APP_KEY` and cannot be changed to name another attachment or MCP.
- **It follows the MCP.** Each download checks the saved permissions and reads the attachment from Gmail again, so a link stops working as soon as you disable or delete the MCP or revoke read access.
- **It only downloads.** The file is served as a download with a sanitized filename and safe headers, never displayed in the browser on your instance's address. Files up to 30 MB are served, which covers what Gmail delivers.

Downloads share the built-in file limits: 60 per 15 minutes for each MCP and client address, and 3 at a time.

## Sending files

A file is too large to pass through a tool call, so an agent attaches one in three steps, as with [iCloud Mail](icloud-mail.md#sending-files):

1. `create_upload_link`, with the `filename` the recipient should see, returns an `upload_id` and a link to this instance.
2. The agent, or you, sends the file to the link as the body of a `PUT` request:

   ```bash
   curl -T report.pdf "https://mcp.example.com/uploads/12/eyJ1cGxvYWQiOi…?signature=…"
   ```

3. `send_message`, `create_draft`, or `update_draft` takes the `upload_id` in `attachments`, replies included. A message carries up to 10 files and 18 MB of them: Gmail sends messages of up to 25 MB, and files take a third more once encoded for mail.

A link takes one file, for the minutes it was made for (15 by default, 60 at most), and an uploaded file can be attached for 60 minutes. A link only takes a file while write access is on and `gmail.compose` or `gmail.send` is granted. A message with files is handed to Gmail through its upload endpoint; one without is sent as before.

## Limits

- **Attachments.** Incoming attachments are downloaded through temporary signed links from `get_attachment_link`, up to 30 MB per file. Outgoing files are attached through `create_upload_link`, 10 and 18 MB at most to a message. `update_draft` removes the files of the draft it replaces: pass again those it should keep.
- **Addresses** are written without display names, 50 at most in each of `to`, `cc`, and `bcc`, and mail is sent from the address of the account.
- **Size.** A page holds 50 results at most. A message returns 20,000 characters of text by default and 100,000 at most, and a thread 50 messages and 100,000 characters together. What is cut is flagged. Of a thread too large to read at once, the messages are read one by one, the newest first, until that limit; `warning` says which ones come with their headers only.
- **HTML mail** without a text version is converted to text.
- **Deleting.** No tool deletes a message permanently: the Trash keeps it for 30 days.
- **Quotas.** Google limits [how often the API is called](https://developers.google.com/workspace/gmail/api/reference/quota) and how many messages an account sends a day.

## Troubleshooting

| What you see                                                      | What to do                                                                                                                          |
| ----------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| **Connect** is disabled with "Set APP_URL to connect with OAuth"  | Set `APP_URL` to the public HTTPS origin and redeploy.                                                                              |
| Google shows `Error 400: redirect_uri_mismatch` after **Connect** | The **Authorized redirect URI** of the OAuth client is not exactly `APP_URL/mcps/oauth/callback`. Fix it in the Cloud console.      |
| "Google rejected the saved authorization"                         | Access was revoked, or the consent screen is still in **Testing** and 7 days have passed. Publish it, then select **Re-authorize**. |
| A tool reports that the Gmail API is not enabled                  | Enable it in the Cloud project of the OAuth client, wait a few minutes, and try again.                                              |
| A tool reports a permission that was not granted                  | Check **Allow write access** if the tool needs it, save, then select **Re-authorize** and keep every permission checked.            |
| A tool reports that the Workspace does not allow the application  | An administrator of the Google Workspace allows its Client ID under **API controls** in the Google Admin console.                   |
| A reply starts a new conversation                                 | Pass `thread_id` and `in_reply_to`, and keep the subject of the message after `Re: `.                                               |

To disconnect completely, delete the MCP in MyMCPs, then remove its access under **Security → Your connections to third-party apps** in your Google account.

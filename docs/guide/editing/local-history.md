---
description: Get back an older version of a file or folder, also without Git.
---

# Local History

Local History keeps versions of your project files on this computer. It works without Git. It keeps a version when you save, when a file changes from outside, and before a Git operation, an agent or a deletion can remove work.

## See and restore

{% stepper %}
{% step %}
### Open the history

Right-click a file or folder in the project tree, or right-click in the editor. Choose **Local History**, then **Show History**.

To see only some lines, select them and choose **Show History for Selection**. For the whole project, choose **Show Project History**.
{% endstep %}

{% step %}
### Pick a version

Select a moment in the list to compare it with the file now. Type into **Search in revisions** to keep the moments whose text holds it. **Create Patch…** saves what changed since the selected moment as a patch file.

![The Local History of a file with its moments and the difference to the file now](../.gitbook/assets/local-history.png)

{% endstep %}

{% step %}
### Bring it back

Click **Revert** for a file, or **Revert All** for several. To take back one change only, use **Revert** beside that change. Feather keeps the current state first.
{% endstep %}
{% endstepper %}

## Deleted files and labels

* To bring back a deleted file, choose **Local History**, then **Recently Deleted…**.
* To mark a moment, click **Put Label…** in the history view.

## Limits

| Setting in `local_history` | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Whether versions are kept. |
| `days` | `5` | How long a version is kept. |
| `maximum_size_mb` | `500` | Size of all history together. The oldest versions go first. |
| `maximum_file_size_kb` | `1024` | Larger files are not kept. |

Files that Git ignores, private files such as `.env` and key files, and excluded files are never kept.

{% hint style="warning" %}
Local History is not a backup. It is on this computer only, and old versions are removed.
{% endhint %}

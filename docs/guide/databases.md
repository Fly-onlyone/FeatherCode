---
description: Browse PostgreSQL, MySQL, MariaDB and SQLite, run SQL and edit rows.
icon: database
---

# Databases

Feather reads the data sources of your project from `.idea/dataSources.xml`, the file that JetBrains IDEs write.

It supports **PostgreSQL**, **MySQL**, **MariaDB** and **SQLite**. A data source of another database is listed with the reason, and Feather does not change it.

## Safety

* Passwords are kept in Windows Credential Manager. Feather never writes a password into a file of the project.
* Nothing connects by itself. Feather connects when you open something that needs the database or run something.
* Feather connects to no database of a project that you have not trusted.
* Edits in a result are not written until you press **Submit**.
* In a console, an `UPDATE` or `DELETE` without `WHERE` asks before it runs. So do `DROP`, `TRUNCATE` and statements that Feather cannot check.

Feather does not read the passwords that your JetBrains IDE stored. Enter them again.

![A console with the question Run this statement, shown for a DELETE without a WHERE condition](.gitbook/assets/database-delete-question.png)

## Add a data source

{% stepper %}
{% step %}
### Open the Database window

Press its button at the right edge of the window.
{% endstep %}

{% step %}
### Press the plus button

Choose the database system and fill in the host, database and user, or the file for SQLite.
{% endstep %}

{% step %}
### Test and save

Press **Test Connection**, then **OK**.
{% endstep %}
{% endstepper %}

A password that you enter in this dialog is stored for this server. **Forget Password** removes it. Without one, Feather asks when it connects, and remembers it only if you turn on **Remember the password on this computer**. If the server of a data source changes, the stored password is not sent to the new one without your answer.

Turn on **Read-only** to make Feather refuse every statement that writes.

For a server behind SSH, turn on **Connect through an SSH tunnel**. Feather uses the `ssh` program of Windows with its keys and settings. It cannot type an SSH password or a key passphrase, so the key must work without a question.

## Run SQL

Select a data source and press `Ctrl+Shift+F10` to open a console. You can also open any `.sql` file and choose its data source in the bar above the text.

| To | Press in a console |
| --- | --- |
| Run the statement at the cursor, or the selection | `Ctrl+Enter` |
| Cancel the statement | `Ctrl+F2` |

The console completes names from the schema that was read before. **Commit: Automatic** commits each statement. With **Commit: By Hand**, a transaction stays open until you press **Commit** or **Roll Back**. Feather asks about an open transaction before it goes away.

## View and edit results

To open a table, select it and press `F4`. A result shows the first 500 rows. **Load More** reads the others. The setting `database.row_limit` changes the number.

Type a condition such as `id > 10` in the filter field (`Ctrl+F`).

| To | Press in the grid |
| --- | --- |
| Edit a cell | `Enter` or `F2` |
| Set `NULL` | `Ctrl+Alt+N` |
| Set the default | `Ctrl+Alt+D` |
| Add a row | `Alt+Insert` |
| Delete rows | `Delete` |
| Revert the selected rows | `Ctrl+Alt+Z` |
| Submit | `Ctrl+Enter` |

{% hint style="warning" %}
**Preview** shows the SQL of your changes. **Submit** does not show it first. Press **Preview** before you submit.
{% endhint %}

If somebody else changed a row in the meantime, nothing is written. Not every result or column can be edited.

![The Database window with a SQLite data source and its tables, and the rows of a table in a result grid](.gitbook/assets/database-table.png)

## Export

Right-click a result and choose **Export…**. You can write CSV, tab-separated text, JSON or SQL `INSERT` statements. The export reads all rows again, also those behind the limit. To copy cells, press `Ctrl+C`, or use **Copy as CSV**, **Copy as JSON** or **Copy as INSERT**.

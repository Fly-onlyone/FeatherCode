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

The dialog lists the data sources at the left, where you can add, remove and duplicate them. Its tabs are **General**, **Options**, **SSH/SSL**, **Schemas** and **Advanced**. You can type in the **URL** field, and the other fields follow it. Keep-alive, the connection timeout, the startup script, the transaction mode and the shown schemas are kept on this computer, not in the project.

A password that you enter in this dialog is stored for this server. **Forget Password** removes it. Without one, Feather asks when it connects, and remembers it only if you turn on **Remember the password on this computer**. If the server of a data source changes, the stored password is not sent to the new one without your answer.

Turn on **Read-only** on the **Options** tab to make Feather refuse every statement that writes.

For a server behind SSH, turn on **Use SSH tunnel** on the **SSH/SSL** tab. Feather uses the `ssh` program of Windows with its keys and settings. It cannot type an SSH password or a key passphrase, so the key must work without a question.

## Run SQL

Select a data source and press `Ctrl+Shift+F10` to open a console. You can also open any `.sql` file and choose its data source in the bar above the text.

| To | Press in a console |
| --- | --- |
| Run the statement at the cursor, or the selection | `Ctrl+Enter` |
| Cancel the statement | `Ctrl+F2` |
| Show the query history | `Ctrl+Alt+E` |

The console completes names from the schema that was read before. **Commit: Automatic** commits each statement. With **Commit: By Hand**, a transaction stays open until you press **Commit** or **Roll Back**. Feather asks about an open transaction before it goes away.

Results appear in the Database Results window. Turn on **In-Editor Results** in the bar above the text to get them below the console instead.

* A statement with `:name` or `?` asks for the values before it runs. `NULL`, `TRUE`, `FALSE` and numbers go in as they are, everything else as a string. Feather remembers the values on this computer. **Parameters** shows them without running anything.
* **Explain Plan** shows the plan of the statement as a tree. It does not run the statement.
* **Explain Analyse** runs the statement and shows the times and row counts in the tree. For a statement that changes data, Feather shows it and asks first, and a read-only data source refuses it. SQLite has no Explain Analyse. MySQL has it from 8.0.18, and only for statements that read.
* A mark in the gutter shows whether a statement that ran succeeded. Press it to run the statement again.
* The query history is kept on this computer. Statements that can hold a password are not kept.

![A console with a query and its rows in Database Results](.gitbook/assets/database-console.png)

## Tables

Double-click a table, or press `F4`, to open it in a tab of the editor.

The toolbar has the pages, reload, the update interval, add row, delete row, revert, preview, submit, the transaction mode, **Go to DDL**, find, transpose, record view, the view, export and import. A page holds 500 rows. Change the number beside the page, or with the setting `database.row_limit`.

**Update** reads the rows again every few seconds. It waits while you have changes that are not submitted or a statement runs. It stops after an error and after **Disconnect**.

Type a condition such as `id > 10` in the **WHERE** field and a list such as `name DESC` in the **ORDER BY** field, then press `Enter`. Both complete the names of the columns. A click on a column header sorts by it. `Alt`+click adds another column. The filter icon in a header keeps only the values that you choose.

**View As** shows the rows as a table, as a tree (also for JSON values) or as text. A line below the grid shows the sum, average, minimum and maximum of the selected numbers.

| To | Press in the grid |
| --- | --- |
| Edit a cell | `Enter` or `F2` |
| Edit the value in a large window | `Shift+Enter` |
| Set `NULL` | `Ctrl+Alt+N` |
| Set the default | `Ctrl+Alt+D` |
| Add a row | `Alt+Insert` |
| Copy a row | `Ctrl+D` |
| Delete rows | `Delete` or `Ctrl+Y` |
| Paste, also several cells | `Ctrl+V` |
| Undo the last change | `Ctrl+Z` |
| Revert the selected rows | `Ctrl+Alt+Z` |
| Submit | `Ctrl+Enter` |
| Go to related rows | `F4` |
| Go to DDL | `Ctrl+B` |
| Find on the page | `Ctrl+F` |
| Go to the WHERE field | `Ctrl+Alt+F` |
| Previous or next page | `Ctrl+Alt+Up`, `Ctrl+Alt+Down` |

The menu of a cell also has **Filter By**, **Go To** (the rows that a foreign key leads to), **Load File** and **Save LOB**. Nothing is written before you press **Submit**.

{% hint style="warning" %}
**Preview Pending Changes** shows the SQL of your changes. **Submit** does not show it first.
{% endhint %}

If somebody else changed a row in the meantime, nothing is written. Not every result or column can be edited.

![A table tab with the rows of the books and the tree of the data source](.gitbook/assets/database-table.png)

## The database tree

Type to search the tree. The arrows go from match to match and `Escape` ends the search. The badge such as **1 of 3** at a data source chooses which schemas are shown. **View Options** puts tables, views and the rest in folders or not, shows empty folders, and hides kinds of objects.

| To | Press in the tree |
| --- | --- |
| Make a data source, console, table, column, index, view or schema | `Alt+Insert` |
| Rename | `Shift+F6` |
| Change the columns of a table | `Ctrl+F6` |
| Drop | `Delete` |
| Go to DDL | `Ctrl+B` |
| Write the SQL of a table or schema | `Ctrl+Alt+G` |
| Show the diagram of a table or schema | `Ctrl+Alt+Shift+U` |

The menu also has **Truncate**, **Copy Table to** and **Import Data from CSV**. Feather shows the SQL of every change before it runs. **Drop** and **Truncate** name the object and its number of rows. Nothing changes a read-only data source or a project that you have not trusted. A CSV file goes into the table completely or not at all.

## Copy a table

**Copy Table to** copies the rows into another schema or data source. Choose the place and the name, then press **Preview** to read the statements, then **Copy**.

* A new table gets the columns, `NOT NULL` and the primary key. Defaults, indexes and foreign keys stay behind. Between different database systems, each column gets the nearest type.
* An existing table gets the rows added, into the columns with the same names.
* All rows go in or none does. A new table goes away again when the rows do not get in.
* Up to 100,000 rows are copied. Use the tools of the database for more.

## Diagrams

Choose **Diagrams**, **Show Diagram** in the menu of a schema or a table. A schema shows all its tables with their foreign keys. A table shows itself and the tables that a key joins with it. The diagram only reads.

| To | Do |
| --- | --- |
| Move a table | Drag it, or select it with `Tab` and press the arrows |
| Move the picture | Drag the background, scroll, or press the arrows with no table selected |
| Zoom | `Ctrl` with the mouse wheel, `Ctrl+=`, `Ctrl+-` |
| Fit all tables into the tab | Click **Fit Content** |
| Save as SVG | `Ctrl+S` |
| Read the tables again and arrange them anew | `F5` |

![A diagram tab with three tables and the lines of their foreign keys, beside the tree of the data source](.gitbook/assets/database-diagram.png)

## Export

Right-click a result and choose **Export…**. You can write CSV, tab-separated text, JSON or SQL `INSERT` statements. The export reads all rows again, also those behind the limit. To copy cells, press `Ctrl+C`, or use **Copy as CSV**, **Copy as JSON** or **Copy as INSERT**.

---
description: Send the requests of .http and .rest files and read the responses.
icon: globe
---

# HTTP client

Feather runs the `.http` and `.rest` files of JetBrains IDEs.

## Send a request

To create a file, choose **File > New HTTP Request** or **Tools > HTTP Client > New HTTP Request**.

```http
### List items
GET https://example.com/items?limit=10
Accept: application/json
```

Press the mark beside the request, or put the cursor in it and press `Ctrl+Shift+F10`. `Ctrl+F2` cancels.

![A request file and its response in the HTTP Client window, with two tests passed](.gitbook/assets/http-response.png)

## The bar above a file

| Button | What it does |
| --- | --- |
| **+** | Adds a request, a variable or a sign-in configuration |
| History | Opens the log of the last requests. Run one again with the mark beside it |
| **Examples** | Opens examples in a scratch file |
| **Convert cURL** | Makes a request of a cURL command |
| Run all | Sends all requests of the file |
| **Run with** | Chooses the environment |

A new variable is typed into the environment file but not saved. Save the file before you run a request.

## Make a request from something else

* Put the cursor on an `http` or `https` address in any file of the project, press `Alt+Enter` and choose **Generate request in HTTP Client**.
* In an OpenAPI or Swagger file (JSON or YAML), press the mark beside an operation. Or press `Alt+Enter`, choose the entry for the API description, and choose an endpoint.

Both write into the scratch file `generated-requests.http`. Read the request before you send it.

The **HTTP Client** window shows the response with its headers, times, tests and redirects.

| To | Press in the HTTP Client window |
| --- | --- |
| Send again | `Ctrl+F5` |
| Save the response | `Ctrl+S` |
| Open the response in the editor | `F4` |
| Next or previous view | `Alt+Right`, `Alt+Left` |
| Search | `Ctrl+F` |

Below the response, a line shows the response code, the time and the length. Fold JSON and XML with the arrows beside the lines. **Wrap Lines** turns wrapping off and on. **Compare With** compares the response with an earlier one.

The same file can hold GraphQL, WebSocket, gRPC and event stream requests. In a WebSocket session, `Ctrl+Enter` sends a message.

To copy a request as cURL, use the menu at the end of the bar.

## Environments

Put variables into `http-client.env.json`. Put passwords and tokens into `http-client.private.env.json`. Choose the environment in the bar above the file.

{% hint style="warning" %}
Do not commit `http-client.private.env.json`. When Feather creates it, it offers to add it to `.gitignore`. If the file exists already, check this yourself.
{% endhint %}

## Scripts and tests

Scripts in JavaScript run before and after a request. A script:

* cannot start programs,
* has no network access of its own (`fetch` and similar are not there),
* can import only JavaScript files inside the project.

TypeScript does not run.

## Safety

* Feather sends nothing from a project that you have not trusted.
* A request can send any file that it names, also one outside the project. Read a request file from somebody else before you send it.
* A response that goes to a file outside the project, or into a `.git` folder, needs your answer.

## History

Feather keeps the last 50 requests of a project in `.idea/httpRequests`, with their responses. When Feather makes the `.idea` folder, its `.gitignore` keeps them out of Git. **Tools > HTTP Client > Show HTTP Requests History** opens the log.

Cookies are kept there too. **Tools > HTTP Client > Show Cookies** opens them. Delete a line and save the file to remove a cookie.

Before it writes the history, Feather replaces with `***`:

* values from the private environment file,
* passwords, client secrets and tokens of sign-in settings, and tokens that Feather got by signing in,
* passphrases that you typed,
* the credentials of the `Authorization` and `Proxy-Authorization` headers,
* the values of the `Cookie` header, and cookie values of 8 characters or more in a response.

{% hint style="danger" %}
Other secrets are stored as they are. This includes a token that you typed into the request file, a token in a response body, and values shorter than 4 characters. Binary responses are saved unchanged. Add `# @no-log` above a request to keep it out of the history, and keep `.idea/httpRequests` out of Git.
{% endhint %}

## What does not work

* `# @use-os-credentials` is ignored.
* The OAuth 2.0 grant type **Implicit** does not work. Use **Authorization Code** with PKCE.
* WebSocket extensions are not supported.

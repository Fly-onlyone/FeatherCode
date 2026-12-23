---
description: Send the requests of .http and .rest files and read the responses.
icon: globe
---

# HTTP client

Feather runs the `.http` and `.rest` files of JetBrains IDEs.

## Send a request

To create a file, choose **File > New HTTP Request**.

```http
### List items
GET https://example.com/items?limit=10
Accept: application/json
```

Press the mark beside the request, or put the cursor in it and press `Ctrl+Shift+F10`. The bar above the file also runs all requests of the file. `Ctrl+F2` cancels.

The **HTTP Client** window shows the response with its headers, times, tests and redirects.

| To | Press in the HTTP Client window |
| --- | --- |
| Send again | `Ctrl+F5` |
| Save the response | `Ctrl+S` |
| Open the response in the editor | `F4` |
| Next or previous view | `Alt+Right`, `Alt+Left` |
| Search | `Ctrl+F` |

The same file can hold GraphQL, WebSocket, gRPC and event stream requests. In a WebSocket session, `Ctrl+Enter` sends a message.

The bar above the file can make a request from a cURL command and copy a request as cURL.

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

Feather keeps the last 50 requests of a project in `.idea/httpRequests`, with their responses. Cookies are kept there too. **Show History** in the bar shows earlier responses.

Before it writes the history, Feather replaces with `***`:

* values from the private environment file,
* passwords, client secrets and tokens of sign-in settings, and tokens that Feather got by signing in,
* passphrases that you typed,
* the credentials of the `Authorization` and `Proxy-Authorization` headers.

{% hint style="danger" %}
Other secrets are stored as they are. This includes a token that you typed into the request file, a token in a response body, and values shorter than 4 characters. Binary responses are saved unchanged. Add `# @no-log` above a request to keep it out of the history, and keep `.idea/httpRequests` out of Git.
{% endhint %}

## What does not work

* `# @use-os-credentials` is ignored.
* The OAuth 2.0 grant type **Implicit** does not work. Use **Authorization Code** with PKCE.
* WebSocket extensions are not supported.

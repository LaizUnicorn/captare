# Custom Uploaders

**Captare's custom uploader format is ShareX's `.sxcu`.** There is no Captare dialect:

- every `.sxcu` file ShareX accepts imports into Captare and works (old ShareX versions
  included, see [Old files](#old-files-and-version));
- every file Captare saves or exports loads unchanged in ShareX: ShareX field names and
  casing, only values ShareX knows, a `Version` that ShareX does not migrate again, and no
  extra keys.

The reference below was checked against ShareX's documentation
(<https://getsharex.com/docs/custom-uploader>) and its source code
(`ShareX.UploadersLib/CustomUploader/*` in ShareX 22.5.0, the latest release when this was
written; the format has not changed since ShareX 13.7.2).

Custom uploaders live as `<Name>.sxcu` files in the uploaders folder,
`~/.config/captare/uploaders/` (mode 0600). Manage them on the **Custom Uploaders** page
(sidebar, or `captare open custom-uploaders`): New, New from Template, Import .sxcu…,
Edit (JSON editor with a syntax reference), Test, Use as Destination, Export…, Delete. The
page also has a step-by-step guide, "How to Add a Custom Uploader".

## Example

```json
{
  "Version": "17.0.0",
  "Name": "My Image Host",
  "DestinationType": "ImageUploader, FileUploader",
  "RequestMethod": "POST",
  "RequestURL": "https://img.example.com/api/upload",
  "Headers": { "Authorization": "Bearer YOUR_API_KEY" },
  "Body": "MultipartFormData",
  "FileFormName": "image",
  "URL": "{json:data.link}",
  "DeletionURL": "https://img.example.com/delete/{json:data.deletehash}",
  "ErrorMessage": "{json:error.message}"
}
```

The service answers `{"data":{"link":"https://img.example.com/AbC.png","deletehash":"x9"}}`;
`URL` takes the link from it, `DeletionURL` builds the deletion link.

## Fields

| Field | Value | Notes |
|---|---|---|
| `Version` | ShareX version, e.g. `"17.0.0"` | Decides the syntax: `13.7.1` or older (or missing) means the old `$…$` syntax. Captare writes `17.0.0` for new and converted files and keeps a newer version it read. |
| `Name` | text | Shown in lists and menus. If empty, the request URL's host is used (as in ShareX). Also the file name: `<Name>.sxcu`. |
| `DestinationType` | flags, comma separated: `ImageUploader`, `TextUploader`, `FileUploader`, `URLShortener`, `URLSharingService` | What the uploader can be used for. Captare treats `URLShortener` and `URLSharingService` both as URL destinations. `None` alone is not usable. |
| `RequestMethod` | `GET`, `POST`, `PUT`, `PATCH`, `DELETE` | Default `POST`. (`RequestType` from old files is read too.) |
| `RequestURL` | URL, syntax allowed | Must be `http(s)://` (plain `http` only with **Allow Insecure HTTP**). `{filename}` and `{input}` are percent-encoded here. |
| `Parameters` | object `name → value`, syntax allowed | Appended as the query string. |
| `Headers` | object `name → value`, syntax allowed | Request headers, e.g. `Authorization`. A `Content-Type` here replaces the one implied by `Body`. |
| `Body` | `None`, `MultipartFormData`, `FormURLEncoded`, `JSON`, `XML`, `Binary` | How the request carries data. |
| `Arguments` | object `name → value`, syntax allowed | Form fields, used with `MultipartFormData` and `FormURLEncoded`. |
| `FileFormName` | text | With `MultipartFormData`: the form field that carries the file (`<input type="file" name="…">`). Without it, a multipart request has no file part (useful for shorteners). |
| `Data` | text | With `JSON` / `XML`: the request body. Only `{input}` and `{filename}` are replaced (JSON- or XML-escaped), plus the name-parser tokens; everything else is sent as written, exactly like ShareX. |
| `URL` | syntax | The result link. Empty: the whole response (trimmed) is the link. |
| `ThumbnailURL` | syntax | Optional. A thumbnail link that cannot be parsed is logged; the upload still succeeds. |
| `DeletionURL` | syntax | Optional, same rule. |
| `ErrorMessage` | syntax | Shown when the server answers with an HTTP error, and also when it answers `200` but `URL` cannot be parsed or is empty (services that report errors in a `200` document). |

Body types:

| `Body` | Content-Type | What is sent |
|---|---|---|
| `None` | - | nothing (parameters only) |
| `MultipartFormData` | `multipart/form-data` | `Arguments` as fields + the file in `FileFormName` (text is sent as a `text/plain` file part) |
| `FormURLEncoded` | `application/x-www-form-urlencoded` | `Arguments` |
| `JSON` | `application/json` | `Data` (must be valid JSON after filling in) |
| `XML` | `application/xml` | `Data` |
| `Binary` | the file's MIME type | the file (or text, or URL) itself |

When exporting, Captare writes what ShareX writes (its `ShouldSerialize*` rules):
`Arguments` only with `MultipartFormData`/`FormURLEncoded`, `FileFormName` only with
`MultipartFormData`, `Data` only with `JSON`/`XML`; enum values in ShareX's spelling
(`"ImageUploader, FileUploader"`, `"POST"`, `"FormURLEncoded"`), and an explicit `Body`.

## Syntax

Syntax works in `RequestURL`, `Parameters`, `Headers` and `Arguments` values, and in
`URL`, `ThumbnailURL`, `DeletionURL` and `ErrorMessage`. Functions that read the response
only make sense in the last four.

| Function | Result | Example |
|---|---|---|
| `{response}` | the whole response body | `https://example.com/{response}` |
| `{responseurl}` | the final URL after redirects (the request URL without one) | `{responseurl}` |
| `{header:name}` | a response header (case-insensitive); empty if missing | `{header:Location}` |
| `{json:path}` / `{json:input\|path}` | a value from JSON (JSONPath) | `{json:data.link}`, `{json:files[0].url}` |
| `{xml:xpath}` / `{xml:input\|xpath}` | a value from XML (XPath) | `{xml:/files/file[1]/url}` |
| `{regex:pattern}` | the whole regex match in the response | `{regex:(?<=href=").+(?=")}` |
| `{regex:pattern\|group}` | a group, by number or name | `{regex:href="(.+)"\|1}`, `{regex:href="(?<url>.+)"\|url}` |
| `{regex:input\|pattern\|group}` | the same on another input | `{regex:{outputurl}\|^(.+)\\.png$\|1}` |
| `{filename}` | the uploaded file's name (percent-encoded in `RequestURL` and the URL fields) | `https://up.example/{filename}` |
| `{input}` | the uploaded text, or the URL being shortened / shared | `"Parameters": {"url": "{input}"}` |
| `{random:a\|b\|…}` | one value picked at random, per upload | `https://{random:i1\|i2}.example.com/` |
| `{select:a\|b\|…}` | asks the user to pick one (a dialog), per upload | `{select:eu\|us}` |
| `{inputbox}`, `{inputbox:title}`, `{inputbox:title\|default}` | asks the user for text (a dialog); `{prompt:…}` is the same | `{inputbox:Album\|screenshots}` |
| `{outputbox:text}`, `{outputbox:title\|text}` | shows text in a window, returns nothing | `{outputbox:Result\|{json:message}}` |
| `{base64:text}` | Base64 of the text | `Basic {base64:user:password}` |
| `{outputurl}` | the parsed `URL` result (Captare, for `ThumbnailURL` / `DeletionURL`) | `{regex:{outputurl}\|^(.+)\\.png$\|1}m.png` |

Functions nest: `{json:{response}|data.link}`, `{base64:{inputbox:Password}}`.

**JSONPath** (as Newtonsoft's `SelectToken`, which ShareX uses; a leading `$.` is
optional): `data.link`, `$.data.link`, `files[0].url`, `files[-1].url`, `['key.with.dots']`,
`files[*].url`, `..url` (recursive), `files[0,2]`, `files[1:3]`, and filters:
`files[?(@.type == 'image')].url`, `items[?(@.size > 10 && @.public)]`,
`items[?(@.name =~ /^shot/i)]` (`==`, `!=`, `<`, `<=`, `>`, `>=`, `=~`, `&&`, `||`, `!`,
existence). When a path matches several values the first is used. Strings are returned
as is, `null` as an empty string, booleans as `True` / `False` (.NET's spelling, like
ShareX), other values as JSON. Inside a syntax field a `|` in a filter must be written `\|`.

**XPath**: `/a/b/c`, `//c`, `*`, positions `b[2]` / `b[last()]` (per parent, as in XPath),
predicates `[@id]`, `[@id='x']`, `[child='x']`, `[text()='x']`, `[local-name()='x']`, a
final `@attr` or `text()`, and `string(…)`. Namespace prefixes are ignored (elements
match by local name). The value of an element is all its text.

**Regex**: .NET-compatible patterns, including look-around (`(?<=…)`, `(?=…)`, `(?!…)`)
and back-references; named groups `(?<name>…)`.

**Name-parser tokens**: in `Parameters`, `Headers`, `Arguments` and `Data` values, ShareX's
file-name tokens are filled in first: `%y` `%yy` `%mo` `%mon` `%mon2` `%d` `%h` `%hh` `%mi`
`%s` `%ms` `%pm` `%w` `%w2` `%wy` `%unix` `%i` `%ia` `%iA` `%iAa` `%ib` `%ix` `%iX` `%rn`
`%ra` `%rna` `%rx` `%rX` `%radjective` `%ranimal` `%remoji` `%guid` `%GUID` `%un` `%uln` `%cn`
`%n` (new line). A number in braces repeats a random token (`%ra{10}`) or pads a counter
(`%i{4}`). A token after a backslash is left alone.

### Escaping

`{`, `}`, `|` and `\` are special in syntax fields; put a backslash before them to use
them literally: `\{`, `\}`, `\|`, `\\`. In the `.sxcu` JSON a backslash is itself escaped,
so the regex `\d+` is written `"{regex:id=(\\\\d+)|1}"` in the file (the field's text is
`{regex:id=(\\d+)|1}`, which both programs read as the pattern `id=(\d+)`).

Captare is a little more lenient than ShareX, so that hand-written files work:

- a `{` that is not followed by a function name and `:` or `}` is literal text (ShareX
  fails on it with "invalid function name");
- a backslash before any other character is kept (`\d`); ShareX drops it (`d`);
- a bare `|` or `}` outside a function is kept; ShareX stops reading the field there;
- a `{json:…}` / `{xml:…}` path that does not match is an error with the path in the
  message (ShareX substitutes an empty string), so a typo is reported instead of
  producing a broken link.

When you save, Captare lists any spot that relies on these leniencies ("works in Captare
but not in ShareX"), so a file you share behaves the same in ShareX.

## Interactive Functions

`{inputbox}` / `{prompt}`, `{select}` and `{outputbox}` open small dialogs during the upload
(also during **Test**), as in ShareX. Cancelling an input or selection cancels the upload.
`"URL": "{outputbox:{response}}"` shows the response and finishes without a link (ShareX's
"no URL expected"). Where no user interface is available (uploads run by the command line without the app),
`{select}` takes its first value, `{inputbox:title|default}` its default (an `{inputbox}`
without a default fails), and `{outputbox}` text is printed to standard error.

## Old Files and `Version`

ShareX changed the syntax twice; Captare reads all three generations:

| Version | Syntax | ShareX today | Captare |
|---|---|---|---|
| none / ≤ 12.3.1 (pre-12.4) | `RequestType`, `ResponseType`, `RegexList`, `$json:a.b$`, `$regex:1,1$` (index into `RegexList`) | refuses ("Unsupported custom uploader") | converted |
| 12.4 - 13.7.1 | `RequestMethod`, `Body`, `$json:a.b$`, `$regex:pattern\|1$` | converted on import | converted |
| ≥ 13.7.2 | `{json:a.b}` | native | native |

Conversion follows ShareX's `CheckBackwardCompatibility`: `$name:args$` becomes
`{name:args}`, literal `{ } | \` are escaped, `$input$` / `$filename$` in `Data` become
`{input}` / `{filename}`, and `Version` becomes `17.0.0`. In addition, Captare inlines
`RegexList` patterns (`$regex:1,1$` → `{regex:<pattern 1>|1}`), turns `ResponseType`
`RedirectionURL` / `LocationHeader` into `{responseurl}` / `{header:Location}`, and, for
files without `Body`, sends `POST` as multipart and moves the arguments of other methods
into the query string (ShareX 12.4's migration). Hand-written files that omit `Version`
but already use `{…}` syntax keep it.

## Captare-Only Options

There are none: everything Captare needs is expressed in ShareX's fields, and Captare
writes no keys of its own. Unknown keys in an imported file are ignored (as ShareX does)
and not written back. Should Captare ever need its own options, the rule is: they go into
one optional `"Captare"` object, which ShareX ignores (it reads `.sxcu` files with
Newtonsoft.Json's default `MissingMemberHandling.Ignore` and skips members it cannot
read), and "Export…" leaves it out.

## Not Supported

- XPath functions other than `string()`, `text()`, `last()` and `local-name()`/`name()` in
  predicates (e.g. `concat`, `substring-after`), axes other than child and `//`, and
  namespace-qualified matching; JSONPath script expressions `[(…)]`.
- ShareX name-parser tokens `%radjective`, `%ranimal`, `%remoji`, `%rf` (reads a file,
  which ShareX also disables for custom uploaders), `%uln`, `%t` / `%pn` (no window at
  upload time), `%ia` / `%iAa` / `%ib` / `%ix` and `%width` / `%height`.
- Arguments that upload several files at once: ShareX does not support that either.

## Security

API keys and passwords are stored in the `.sxcu` file itself (the uploaders folder is
private, files are mode 0600). Remove keys before sharing an exported file, and import
files only from sources you trust: a custom uploader decides where your files are sent.
Imported files are limited in size (1 MiB), entries and field length; regexes are bounded
(program size and backtracking), and no syntax function reads files, the environment or
the network.

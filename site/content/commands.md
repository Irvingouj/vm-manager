# The tool's commands

Every command of the tool `vibe` 0.1.11, as `vibe <command> --help` prints it. `vibe --help` lists them all; that list and the exit codes are at the end of this page.

## Signing in

### `vibe sign-in`

```text
Sign the tool in to an installation, and keep its credential in your own configuration folder

Usage: vibe sign-in [OPTIONS] --domain <DOMAIN>

Options:
      --domain <DOMAIN>
          The installation's domain: the tool speaks HTTPS to api.<domain>
      --port <PORT>
          The port of HTTPS (443 when not given)
      --resolve <RESOLVE>
          Connect to this IP address (IPv4 or IPv6, written alone) in place of what the system resolves api.<domain> to; nothing else changes: the certificate is checked for api.<domain>
      --connect <CONNECT>
          Plain HTTP instead, to an installation on this machine: a loopback address and port, such as 127.0.0.1:8080 or [::1]:8080
      --stand-in-user <STAND_IN_USER>
          Development only, while sign-in is the stand-in: the User to sign in as
      --stand-in-groups <STAND_IN_GROUPS>
          Development only: the User's Groups, comma-separated
      --no-browser
          Do not open a browser here: show an address to open on any device, and a check code to type there
      --timeout <TIMEOUT>
          How long to wait for the sign-in in the browser, in seconds [default: 300]
      --json
          Print exactly one JSON object on standard output
  -h, --help
          Print help
```

### `vibe sign-out`

```text
End the tool's credential at the installation and remove it from this machine

Usage: vibe sign-out [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe whoami`

```text
Who the tool is signed in as: the User, their Groups, the installation

Usage: vibe whoami [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```


## The agent interface

### `vibe mcp`

```text
Serve the Builder's commands over MCP on standard input and output

Usage: vibe mcp

Options:
  -h, --help  Print help
```


## Making an Application

### `vibe new`

```text
Make a new Application with a simple page or a Vite and TypeScript frontend

Usage: vibe new [OPTIONS] <NAME>

Arguments:
  <NAME>  The Application's name: a lower-case DNS label (letters, digits and hyphens), which becomes its address

Options:
      --directory <DIRECTORY>  Where to make the project: a missing or empty folder. Without it, ./<name>
      --template <TEMPLATE>    Build browser TypeScript with Vite instead of using the default page [possible values: vite]
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe docs`

```text
Browse or search the offline Builder reference bundled with this tool

Usage: vibe docs [OPTIONS] [TOPIC]

Arguments:
  [TOPIC]  Open an exact topic id. Omit it to list the topics

Options:
      --search <TEXT>        Find literal text in titles, ids, summaries and examples, ignoring ASCII case
      --project <DIRECTORY>  Compare the installed SDK here instead of in the current directory [default: .]
      --json                 Print exactly one JSON object on standard output
  -h, --help                 Print help
```

### `vibe check`

```text
Check whether the project will deploy: its Manifest, its Resources, its migrations, its types and whether it loads, every problem with its fix

Usage: vibe check [OPTIONS]

Options:
      --project <PROJECT>  The project to check; without it, the current directory
      --timeout <TIMEOUT>  The longest the whole check may take, in seconds (1 to 3600; 300 without it)
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe generate`

```text
Generate the next migration from src/db/schema.ts into migrations/, stopping before one that destroys data

Usage: vibe generate [OPTIONS]

Options:
      --project <PROJECT>  The project; without it, the current directory
      --name <NAME>        The migration's name after its number (0001_<name>): 1 to 100 lower-case letters, digits and _. Without it, drizzle-kit's own
      --allow-data-loss    Generate a migration that destroys data (drops a table, a column or a schema, or changes a type to one that is not wider). Only when the Builder has clearly said that this data may be lost
      --empty              Write an empty migration, for SQL of your own (such as copying values); only when the schema is in step with the migrations
      --timeout <TIMEOUT>  The longest the command may take, in seconds (1 to 3600; 300 without it)
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe sdk`

```text
Manage the project's SDK

Usage: vibe sdk <COMMAND>

Commands:
  update  Install the SDK bundled with this tool using npm, without running lifecycle scripts
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe sdk update`

```text
Install the SDK bundled with this tool using npm, without running lifecycle scripts

Usage: vibe sdk update [OPTIONS]

Options:
      --project <PROJECT>  The project to update; without it, the current directory
      --timeout <TIMEOUT>  The longest the update may take, in seconds (1 to 3600; 300 without it)
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```


## Resources

### `vibe capabilities`

```text
Show bundled SDK support, local simulation, installation limits and your Resource access

Usage: vibe capabilities [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe resources`

```text
Every registered Resource: its description, your Access level, and whom to ask

Usage: vibe resources [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe pull`

```text
Pull a Resource's structure into the project, as a typed Drizzle definition (resources/<name>/schema.ts) and its link (resources/<name>/index.ts)

Usage: vibe pull [OPTIONS] <RESOURCE>

Arguments:
  <RESOURCE>  The Resource whose structure to pull

Options:
      --project <PROJECT>  The project to write into; without it, the current directory
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe outbound`

```text
The hosts Applications may call, as the Platform administrators listed them, and who added each

Usage: vibe outbound [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe secrets`

```text
List an Application's Secret names, destinations and schemes

Usage: vibe secrets [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe limits`

```text
The limits of every request here (its time, CPU, memory, calls, response and statements), each with its unit and default, and who set it

Usage: vibe limits [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe retention`

```text
The retention period for future deletions: 30 days by default, and who set the period now

Usage: vibe retention [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```


## Running it on your computer

### `vibe dev`

```text
Keep the project running on this machine and serve it to your browser at http://<name>.localhost:7480/, as the test User you choose there; rebuilt when the project changes, until interrupted

Usage: vibe dev [OPTIONS]

Options:
      --vite               Run the project's trusted Vite installation against browser/ instead of static files
      --port <PORT>        The port to listen on, on 127.0.0.1 and ::1 only (1 to 65535) [default: 7480]
      --project <PROJECT>  The project; without it, the current directory
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe request`

```text
Run the project on this machine, beside a private Postgres with an empty stand-in of each pulled Resource, and send it one request as a test User of vibe.dev.json (--as builder, --as outsider, ...)

Usage: vibe request [OPTIONS] --as <TEST USER> <PATH>

Arguments:
  <PATH>  The path to ask for: it begins with /, and may have a query

Options:
      --as <TEST USER>         The test User of vibe.dev.json to send the request as (builder, outsider, ...)
      --method <METHOD>        The method: GET without a body, POST with one; any token is taken
      --header <HEADER>        A header, "<name>: <value>"; may be given several times. Host, Content-Length and x-vm-* are the tool's
      --data <DATA>            The body, as text (at most 1 MiB)
      --data-file <DATA_FILE>  The body, the bytes of this file (at most 1 MiB)
      --project <PROJECT>      The project; without it, the current directory
      --timeout <TIMEOUT>      The longest the whole run may take, in seconds (1 to 3600; 300 without it)
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe local`

```text
The project's local runs: what they recorded (operation-log, change-history), and reset, which starts the local databases over

Usage: vibe local <COMMAND>

Commands:
  operation-log   The local Operation log: the newest entries of the project's local runs, oldest first
  change-history  The local Change history of the own database: the newest changes first, of one table or of all
  reset           Start the local databases over: the own database, the stand-ins, the local Versions and records are made again from nothing, with every migration and the test rows. The project is not touched
  help            Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe local operation-log`

```text
The local Operation log: the newest entries of the project's local runs, oldest first

Usage: vibe local operation-log [OPTIONS]

Options:
      --limit <LIMIT>      How many entries, the newest (1 to 1000; 100 without it) [default: 100]
      --project <PROJECT>  The project; without it, the current directory
      --timeout <TIMEOUT>  The longest the whole command may take, in seconds (1 to 3600; 300 without it)
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe local change-history`

```text
The local Change history of the own database: the newest changes first, of one table or of all

Usage: vibe local change-history [OPTIONS]

Options:
      --table <TABLE>      Only the changes of this table: [schema.]table (public without a schema)
      --limit <LIMIT>      How many changes, the newest (1 to 1000; 100 without it) [default: 100]
      --project <PROJECT>  The project; without it, the current directory
      --timeout <TIMEOUT>  The longest the whole command may take, in seconds (1 to 3600; 300 without it)
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe local reset`

```text
Start the local databases over: the own database, the stand-ins, the local Versions and records are made again from nothing, with every migration and the test rows. The project is not touched

Usage: vibe local reset [OPTIONS]

Options:
      --project <PROJECT>  The project; without it, the current directory
      --timeout <TIMEOUT>  The longest the whole reset may take, in seconds (1 to 3600; 300 without it)
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```


## Hosted Git

### `vibe clone`

```text
Check out an Application's hosted Git history in a new directory

Usage: vibe clone [OPTIONS] <APPLICATION> <DIRECTORY>

Arguments:
  <APPLICATION>
  <DIRECTORY>

Options:
      --commit <COMMIT>  Retrieve a previous pushed commit by its full SHA-1
      --json             Print exactly one JSON object on standard output
  -h, --help             Print help
```

### `vibe source-target`

```text
Preview the hosted Git destination and confirmation. Ask the Builder before each upload

Usage: vibe source-target [OPTIONS]

Options:
      --project <PROJECT>
      --application <APPLICATION>  Preview a push from a plain Git repository without reading a Manifest
      --json                       Print exactly one JSON object on standard output
  -h, --help                       Print help
```

### `vibe push`

```text
Publish committed HEAD for Contributors without deploying

Usage: vibe push [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>

Options:
      --project <PROJECT>

      --allow-source-upload
          Only after asking the Builder to approve this upload of the whole repository history, including deleted files, to the hosted Git repository
      --confirm-source <CONFIRM_SOURCE>
          Required with --allow-source-upload. Use the confirmation from vibe source-target only after Builder approval
      --json
          Print exactly one JSON object on standard output
  -h, --help
          Print help
```

### `vibe pushes`

```text
List the latest 50 signed-in pushes, newest first

Usage: vibe pushes [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```


## Deploying

Before each `vibe deploy` or `vibe push`, run `vibe source-target --json` (add `--application <name>` for a plain Git repository). Show the Builder the installation, User, Application, commit and the built-in Git destination. Ask for approval to upload the entire reachable Git history of the project repository (the project must be its working-tree root; a project inside a larger repository is refused), including deleted files and history beyond the project commit. All Contributors can read hosted source; built-in Git is the only destination and Git remotes that employees use independently are outside the platform. Only after approval pass both `--allow-source-upload --confirm-source <confirmation>` for this invocation. A `create-` confirmation authorizes creation only. Ask separately for `--allow-data-loss`. A push can survive a failed deployment. After a lost reply, check `vibe pushes <name>`, the hosted Git ref and `vibe versions <name>` before asking again. A new command may record another push.

### `vibe deploy`

```text
Deploy the project: build it on this machine from its last commit, check it, and send it as the Application's new Version, which goes live at its address

Usage: vibe deploy [OPTIONS]

Options:
      --allow-source-upload
          Only after asking the Builder to approve this upload of the whole repository history, including deleted files, to the hosted Git repository
      --confirm-source <CONFIRM_SOURCE>
          Required with --allow-source-upload. Use the confirmation from vibe source-target only after Builder approval
      --project <PROJECT>
          The project to deploy; without it, the current directory
      --allow-data-loss
          Deploy although a migration this Version adds destroys data while the Application already has a Version. Only when the Builder has clearly said that this data may be lost
      --build-static
          Run the trusted commit's npm build locally and deploy its fresh public/ files. Commit package.json, package-lock.json and browser/ sources. Ignore /public/ in .gitignore and untrack previous output with git rm -r --cached public
      --timeout <TIMEOUT>
          Limit preparation to 1–3600 seconds (default: 300). Creating the Application, publishing Source, sending static files and sending the Version each have their own limits
      --json
          Print exactly one JSON object on standard output
  -h, --help
          Print help
```

### `vibe versions`

```text
The Application's Versions: each one's commit, when and by whom it was deployed, and which one serves

Usage: vibe versions [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --limit <LIMIT>  How many of the newest Versions to print: 1 to 1000 [default: 100]
      --json           Print exactly one JSON object on standard output
  -h, --help           Print help
```

### `vibe drift`

```text
Compare the serving Version with the last pull of each shared database.

Contributors need a current Grant for details. Removed or retyped tables and columns are breaking. The report never stops serving.

Usage: vibe drift [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>
          The Application, by name

Options:
      --after <AFTER>
          Continue after the application:resource pair printed on the previous page

      --json
          Print exactly one JSON object on standard output

  -h, --help
          Print help (see a summary with '-h')
```

### `vibe go-back`

```text
Serve an earlier Version again, at once: the one before the serving Version, or --to <number>. Migrations are not undone

Usage: vibe go-back [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --to <TO>  The Version to serve instead: an earlier one than the serving Version. Without it, the one just before
      --json     Print exactly one JSON object on standard output
  -h, --help     Print help
```

### `vibe logs`

```text
What the Application printed and the errors it did not catch, request by request; --follow prints new entries as they come

Usage: vibe logs [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --request <REQUEST>  Only the entry of this request: a response's x-vm-request-id
      --after <AFTER>      Only the entries after this cursor: the `next` of an earlier run
      --limit <LIMIT>      How many entries, 1 to 1000 (100 without it): the newest, or the oldest after --after
      --follow             Go on printing new entries as they are made, until interrupted
      --json               Print exactly one JSON object on standard output
  -h, --help               Print help
```

### `vibe delete`

```text
Delete an Application. Ask the Builder first.

For every invocation, ask the Builder first and get explicit agreement for that deletion before repeating the exact name with --confirm. Serving stops immediately and the Application disappears from lists.

Only a Platform administrator can restore it with vibe admin restore <application> within the 30-day retention period; the period is 30 days by default, and a Platform administrator can set another period for future deletions. Restoration is unavailable through MCP. When the retention period ends, cleanup permanently removes the own database, Application private Storage, Secrets, Jobs and their history, Application Logs, Change history, Versions, static files and staged pieces, permissions, and the local hosted Git repository and its push records. Employees' own Git remotes are outside the platform and untouched. Backups may still contain copies made before removal.

Usage: vibe delete [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>
          The Application whose name the Builder must confirm

Options:
      --confirm <APPLICATION>
          Repeat the exact Application name after asking the Builder on this invocation

      --json
          Print exactly one JSON object on standard output

  -h, --help
          Print help (see a summary with '-h')
```


## Scheduled and background work

### `vibe jobs`

```text
Run, schedule and manage your own Jobs

Usage: vibe jobs [OPTIONS] <COMMAND>

Commands:
  run       Queue one occurrence now
  schedule  Queue recurring work, starting after the first interval
  list      List your Jobs, newest first
  pause     Stop future occurrences and retries
  resume    Resume paused or blocked work with this sign-in
  cancel    Permanently stop future occurrences and retries
  help      Print this message or the help of the given subcommand(s)

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe jobs run`

```text
Queue one occurrence now

Usage: vibe jobs run [OPTIONS] <APPLICATION> <NAME>

Arguments:
  <APPLICATION>  The Application, by name
  <NAME>         Name declared in the Manifest

Options:
      --payload <JSON>  At most 16 KiB of JSON [default: null]
      --json            Print exactly one JSON object on standard output
  -h, --help            Print help
```

### `vibe jobs schedule`

```text
Queue recurring work, starting after the first interval

Usage: vibe jobs schedule [OPTIONS] --every <SECONDS> <APPLICATION> <NAME>

Arguments:
  <APPLICATION>  The Application, by name
  <NAME>         Name declared in the Manifest

Options:
      --payload <JSON>   At most 16 KiB of JSON [default: null]
      --every <SECONDS>  Whole seconds between occurrences (1 to 31536000)
      --json             Print exactly one JSON object on standard output
  -h, --help             Print help
```

### `vibe jobs list`

```text
List your Jobs, newest first

Usage: vibe jobs list [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe jobs pause`

```text
Stop future occurrences and retries

Usage: vibe jobs pause [OPTIONS] <APPLICATION> <ID>

Arguments:
  <APPLICATION>  The Application, by name
  <ID>           Job id from `vibe jobs list`

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe jobs resume`

```text
Resume paused or blocked work with this sign-in

Usage: vibe jobs resume [OPTIONS] <APPLICATION> <ID>

Arguments:
  <APPLICATION>  The Application, by name
  <ID>           Job id from `vibe jobs list`

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe jobs cancel`

```text
Permanently stop future occurrences and retries

Usage: vibe jobs cancel [OPTIONS] <APPLICATION> <ID>

Arguments:
  <APPLICATION>  The Application, by name
  <ID>           Job id from `vibe jobs list`

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```


## Sharing and Contributors

### `vibe applications`

```text
The Applications you contribute to and those shared with you: name, description, address, and which is which

Usage: vibe applications [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe show`

```text
An Application: its address, serving Version, Contributors and whom it is shared with

Usage: vibe show [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe share`

```text
Share the Application: let people, Groups or everyone signed in open it (--user, --email, --group, --everyone; each as often as needed)

Usage: vibe share [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>|--everyone> <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: the one who signed in here with it
      --group <GROUP>          A Group from the company's directory, by its name
      --platform-group <NAME>  A Group of the platform, by its name (vibe groups lists them)
      --everyone               Everyone who can sign in to the installation
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe unshare`

```text
Stop sharing the Application with people, Groups or everyone

Usage: vibe unshare [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>|--everyone> <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: the one who signed in here with it
      --group <GROUP>          A Group from the company's directory, by its name
      --platform-group <NAME>  A Group of the platform, by its name (vibe groups lists them)
      --everyone               Everyone who can sign in to the installation
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe contributors`

```text
Change who maintains the Application: vibe contributors add|remove

Usage: vibe contributors <COMMAND>

Commands:
  add     Make people or Groups Contributors of the Application: they can open it, deploy it, and change both of its lists
  remove  Take people or Groups off the Application's Contributors (one must be left)
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe contributors add`

```text
Make people or Groups Contributors of the Application: they can open it, deploy it, and change both of its lists

Usage: vibe contributors add [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>> <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: the one who signed in here with it
      --group <GROUP>          A Group from the company's directory, by its name
      --platform-group <NAME>  A Group of the platform, by its name (vibe groups lists them)
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe contributors remove`

```text
Take people or Groups off the Application's Contributors (one must be left)

Usage: vibe contributors remove [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>> <APPLICATION>

Arguments:
  <APPLICATION>  The Application, by name

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: the one who signed in here with it
      --group <GROUP>          A Group from the company's directory, by its name
      --platform-group <NAME>  A Group of the platform, by its name (vibe groups lists them)
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe groups`

```text
The Groups of the platform, by name, with their descriptions: the Groups Platform administrators keep here, which can be named where access is given

Usage: vibe groups [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```


## For Platform administrators

`vibe serve` is the program the image runs; `vibe setup` is run inside the installation's container: `docker compose exec vibe vibe setup`.

### `vibe serve`

```text
Serve Applications, each on <name>.<domain>, and the platform's API on api.<domain>. The platform database is named by VIBE_DATABASE_URL, the installation's key is VIBE_SECRET_KEY.

The installation's key, VIBE_SECRET_KEY (32 random bytes in base64, as `openssl rand -base64 32` makes them), seals the logins of database Resources and the passwords of Applications' own databases; without it the program serves all the same, and no database Resource and no own database is served.

To serve HTTPS itself, with no reverse proxy before it, set both VIBE_TLS_CERT_FILE, the PEM file of the certificate for *.<domain> and its chain, and VIBE_TLS_KEY_FILE, the PEM file of its private key (RSA of 2048 to 4096 bits, ECDSA on P-256 or P-384, or Ed25519); they are read again when they change. Without them it serves plain HTTP.

Usage: vibe serve [OPTIONS] --domain <DOMAIN> --listen <LISTEN>

Options:
      --domain <DOMAIN>
          The installation's domain

      --listen <LISTEN>
          The address to listen on; port 0 picks a free one

      --stand-in-sign-in
          Development only: the caller states the User in x-vm-stand-in-* headers

      --administrators-group <ADMINISTRATORS_GROUP>
          With the stand-in only: the Group whose members are Platform administrators, besides the administrators' list. With OIDC the list alone decides (vibe admin administrators)

      --tool-credential-lifetime <TOOL_CREDENTIAL_LIFETIME>
          How long a tool credential lives from its sign-in, in seconds

          [default: 2592000]

      --public-scheme <PUBLIC_SCHEME>
          How a browser reaches the installation: https (the default) or http

          [default: https]
          [possible values: https, http]

      --public-port <PUBLIC_PORT>
          The port a browser reaches the installation at: 443 with https, the listening port with http, without it

      --session-renewal <SESSION_RENEWAL>
          How long the Groups read at sign-in are used before the identity provider is asked again, in seconds

          [default: 600]

      --session-lifetime <SESSION_LIFETIME>
          How long a session lives from its sign-in, in seconds

          [default: 43200]

      --storage-root <STORAGE_ROOT>
          The one directory beneath which every Storage Resource's directory is: an absolute path. Without it, no Storage Resource can be registered

      --outbound-private <RANGE>
          An address or range in CIDR form whose outbound calls are opened all the same (an installation whose outside is partly inside): at most 16 times. Without it, nothing inside the machine's network or the machine itself is ever called, whatever the list says

  -h, --help
          Print help (see a summary with '-h')
```

### `vibe setup`

```text
Print the setup credential, good for 24 hours for connecting OIDC once (vibe admin connect-oidc). The platform database is named by VIBE_DATABASE_URL

Usage: vibe setup [OPTIONS]
       vibe setup <COMMAND>

Commands:
  administrator  Add people, addresses and Groups to the administrators' list, on the installation's host, with no sign-in: the way back in when nobody on the list can sign in. It never removes. A running program follows within 5 seconds. The platform database is named by VIBE_DATABASE_URL
  help           Print this message or the help of the given subcommand(s)

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe setup administrator`

```text
Add people, addresses and Groups to the administrators' list, on the installation's host, with no sign-in: the way back in when nobody on the list can sign in. It never removes. A running program follows within 5 seconds. The platform database is named by VIBE_DATABASE_URL

Usage: vibe setup administrator [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>>

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: someone who has not signed in yet is kept by the address until they do
      --group <GROUP>          A Group of the company's sign-in: its members are Platform administrators
      --platform-group <NAME>  A Group of the platform (vibe groups lists them): its members are Platform administrators
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin`

```text
Commands for Platform administrators: connect OIDC, see and disable Applications, read the Operation log, and keep the outbound hosts, the Resources and their Grants

Usage: vibe admin <COMMAND>

Commands:
  connect-oidc      Connect OIDC, with the setup credential or as a Platform administrator signed in
  applications      List every Application of the installation, a page at a time: its Declared access, Contributors, sharing, whether it is disabled, and its usage over the last 30 days
  drift             Report shared database drift for all serving Versions, including disabled Applications
  disable           Disable an Application: its address answers that it is disabled, requests in flight included, and none of its code runs, until it is enabled
  enable            Enable a disabled Application: it is served again by the Version that serves now
  restore           Restore a deleted Application within its retention period: 30 days by default, and a Platform administrator can set another period for future deletions. After the retention period ends, cleanup permanently removes the own database, Application private Storage, Secrets, Jobs and their history, Application Logs, Change history, Versions, static files and staged pieces, permissions, and hosted Git repository push records; external Git repositories are untouched
  operation-log     Read the Operation log, newest page first, filtered
  outbound          Allow Applications to call a host, or stop allowing it: add, remove
  secret            Set or remove an Application Secret for one HTTPS destination
  limits            Set a limit of every request, or put it back to its default: set, reset
  retention         Set the retention period for future deletions, or put it back to its default: set, reset
  resources         Every Resource of the installation, a page at a time, or one by name: its logins (never their values), whether it is served, its Grants and its place
  resource          Register a Resource, replace its logins, or change its description, owner and contact
  grant             Give a person, a Group or everyone signed in access to a Resource, or change its level
  revoke            Take a person's, a Group's or everyone's access to a Resource away
  grants            The Grants of a Resource, or the Grants a person, an address, a Group or everyone holds
  administrators    The administrators' list: the people, addresses and Groups who are Platform administrators; add and remove change it
  group             The Groups of the platform: create, show, describe, members add and remove, remove
  directory-groups  The directory's Groups the platform has been told of, by name then id, each with the id a Grant or a list names it by
  help              Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin connect-oidc`

```text
Connect OIDC, with the setup credential or as a Platform administrator signed in.

With the setup credential in VIBE_SETUP_CREDENTIAL, --domain says where the installation is: over HTTPS, with --port and --resolve as for vibe sign-in, or over plain HTTP on this machine with --connect. Without it, the command goes to the installation the tool is signed in to. The client secret is read from VIBE_OIDC_CLIENT_SECRET.

Usage: vibe admin connect-oidc [OPTIONS] --issuer <ISSUER> --client-id <CLIENT_ID>

Options:
      --domain <DOMAIN>
          With the setup credential: the installation's domain

      --port <PORT>
          The port of HTTPS (443 when not given)

      --resolve <RESOLVE>
          Connect to this IP address (IPv4 or IPv6, written alone) in place of what the system resolves api.<domain> to; nothing else changes: the certificate is checked for api.<domain>

      --connect <CONNECT>
          Plain HTTP instead, to an installation on this machine: a loopback address and port, such as 127.0.0.1:8080 or [::1]:8080

      --issuer <ISSUER>
          The identity provider's issuer, https://... (http:// only on a loopback host)

      --client-id <CLIENT_ID>
          The platform's client id at the identity provider

      --administrator-email <ADDRESS>
          A person to put on the administrators' list, by their email address (kept until they sign in when nobody has it yet); may be given several times

      --administrator-user <ID>
          A person to put on the administrators' list, by their user id; may be given several times

      --administrator-group <GROUP>
          A Group to put on the administrators' list: its members are Platform administrators; may be given several times. None of the three is needed when the list has an entry already

      --administrator-platform-group <NAME>
          A Group of the platform to put on the administrators' list, by its name; may be given several times

      --groups-claim <GROUPS_CLAIM>
          The ID token's claim that holds the person's Groups (groups without it)

      --scopes <SCOPES>
          The scopes asked for, separated by spaces; openid is always asked. With --directory entra, User.Read is added when it is not there

      --directory <DIRECTORY>
          Ask the company's directory for a person's Groups: entra (Microsoft Entra ID, with the person's own access token) or google (Google Workspace, with a service account's key)

      --directory-ask <WHEN>
          With --directory entra: when-elsewhere (only for a person whose token says their Groups are elsewhere; without it) or always

      --google-key-file <PATH>
          With --directory google: the service account's key file, read by the tool and sent in the request (never printed); at most 16 KiB

      --google-subject <ADDRESS>
          With --directory google: the address of an administrator the service account acts as (domain-wide delegation)

      --directory-endpoint <URL>
          Where the directory is asked instead of the vendor's own address (https://..., http:// only on a loopback host)

      --json
          Print exactly one JSON object on standard output

  -h, --help
          Print help (see a summary with '-h')
```

### `vibe admin administrators`

```text
The administrators' list: the people, addresses and Groups who are Platform administrators; add and remove change it

Usage: vibe admin administrators [OPTIONS]
       vibe admin administrators <COMMAND>

Commands:
  add     Add people, addresses and Groups to the administrators' list: from the next request on, they are Platform administrators
  remove  Take entries off the list: from the next request on, they are no longer Platform administrators (unless a Group on the list still makes them one)
  help    Print this message or the help of the given subcommand(s)

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin administrators add`

```text
Add people, addresses and Groups to the administrators' list: from the next request on, they are Platform administrators

Usage: vibe admin administrators add [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>>

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: someone who has not signed in yet is kept by the address until they do
      --group <GROUP>          A Group of the company's sign-in: its members are Platform administrators
      --platform-group <NAME>  A Group of the platform (vibe groups lists them): its members are Platform administrators
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin administrators remove`

```text
Take entries off the list: from the next request on, they are no longer Platform administrators (unless a Group on the list still makes them one)

Usage: vibe admin administrators remove [OPTIONS] <--user <ID>|--email <ADDRESS>|--group <GROUP>|--platform-group <NAME>>

Options:
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: someone who has not signed in yet is kept by the address until they do
      --group <GROUP>          A Group of the company's sign-in: its members are Platform administrators
      --platform-group <NAME>  A Group of the platform (vibe groups lists them): its members are Platform administrators
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin applications`

```text
List every Application of the installation, a page at a time: its Declared access, Contributors, sharing, whether it is disabled, and its usage over the last 30 days

Usage: vibe admin applications [OPTIONS]

Options:
      --after <AFTER>  Only the Applications whose name comes after this one
      --limit <LIMIT>  How many Applications at most (1 to 100; 100 without it)
      --json           Print exactly one JSON object on standard output
  -h, --help           Print help
```

### `vibe admin drift`

```text
Report shared database drift for all serving Versions, including disabled Applications.

Compare each build with the latest successful pull. A missing baseline means the platform cannot say whether the change is breaking.

Usage: vibe admin drift [OPTIONS]

Options:
      --after <AFTER>
          Continue after the application:resource pair printed on the previous page

      --json
          Print exactly one JSON object on standard output

  -h, --help
          Print help (see a summary with '-h')
```

### `vibe admin disable`

```text
Disable an Application: its address answers that it is disabled, requests in flight included, and none of its code runs, until it is enabled

Usage: vibe admin disable [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin enable`

```text
Enable a disabled Application: it is served again by the Version that serves now

Usage: vibe admin enable [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin restore`

```text
Restore a deleted Application within its retention period: 30 days by default, and a Platform administrator can set another period for future deletions. After the retention period ends, cleanup permanently removes the own database, Application private Storage, Secrets, Jobs and their history, Application Logs, Change history, Versions, static files and staged pieces, permissions, and hosted Git repository push records; external Git repositories are untouched

Usage: vibe admin restore [OPTIONS] <APPLICATION>

Arguments:
  <APPLICATION>  The Application

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin operation-log`

```text
Read the Operation log, newest page first, filtered

Usage: vibe admin operation-log [OPTIONS]

Options:
      --user <USER>                Only the entries of this User (their id)
      --application <APPLICATION>  Only the entries of this Application
      --resource <RESOURCE>        Only the entries on this Resource
      --host <HOST>                Only the entries whose host is exactly this: a fetch's host, as the list writes it
      --outcome <OUTCOME>          Only the entries of this outcome [possible values: allowed, refused, failed, unfinished]
      --since <SINCE>              Only the entries written at or after this time (RFC 3339 with an offset, such as 2026-11-21T10:00:00Z)
      --until <UNTIL>              Only the entries written before this time (RFC 3339 with an offset)
      --before <BEFORE>            Only the entries whose id is below this one (the `earlier` of a page)
      --limit <LIMIT>              How many entries at most (1 to 1000; 100 without it)
      --json                       Print exactly one JSON object on standard output
  -h, --help                       Print help
```

### `vibe admin outbound`

```text
Allow Applications to call a host, or stop allowing it: add, remove

Usage: vibe admin outbound <COMMAND>

Commands:
  add     Allow Applications to call a host: from the next call on, nothing deployed again
  remove  Stop allowing it: from the next call on
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin outbound add`

```text
Allow Applications to call a host: from the next call on, nothing deployed again

Usage: vibe admin outbound add [OPTIONS] <HOST>

Arguments:
  <HOST>  The entry: a name, a name with a port, a wildcard (`*.example.com`), or an address (`203.0.113.7`, `[2001:db8::7]`), each with or without a port

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin outbound remove`

```text
Stop allowing it: from the next call on

Usage: vibe admin outbound remove [OPTIONS] <HOST>

Arguments:
  <HOST>  The entry: a name, a name with a port, a wildcard (`*.example.com`), or an address (`203.0.113.7`, `[2001:db8::7]`), each with or without a port

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin secret`

```text
Set or remove an Application Secret for one HTTPS destination

Usage: vibe admin secret <COMMAND>

Commands:
  set     Set or replace a Secret. Pipe or redirect one value on standard input (1 to 4096 visible ASCII characters, no spaces)
  remove  Remove a Secret. Takes effect on the next call
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin secret set`

```text
Set or replace a Secret. Pipe or redirect one value on standard input (1 to 4096 visible ASCII characters, no spaces)

Usage: vibe admin secret set [OPTIONS] --host <HOST> --kind <KIND> <APPLICATION> <NAME>

Arguments:
  <APPLICATION>  The Application, by name
  <NAME>         The name used in the Manifest's secrets list

Options:
      --json         Print exactly one JSON object on standard output
      --host <HOST>  Exact HTTPS host and optional port. The outbound list still applies
      --kind <KIND>  [possible values: bearer, api-key]
  -h, --help         Print help
```

### `vibe admin secret remove`

```text
Remove a Secret. Takes effect on the next call

Usage: vibe admin secret remove [OPTIONS] <APPLICATION> <NAME>

Arguments:
  <APPLICATION>  The Application, by name
  <NAME>         The name used in the Manifest's secrets list

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin limits`

```text
Set a limit of every request, or put it back to its default: set, reset

Usage: vibe admin limits <COMMAND>

Commands:
  set    Set a limit: from the next request on, in every Application, nothing deployed again
  reset  Put a limit back to its default: from the next request on
  help   Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin limits set`

```text
Set a limit: from the next request on, in every Application, nothing deployed again

Usage: vibe admin limits set [OPTIONS] <NAME> <VALUE>

Arguments:
  <NAME>   The limit's name, as `vibe limits` lists them
  <VALUE>  The whole number, in the limit's unit

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin limits reset`

```text
Put a limit back to its default: from the next request on

Usage: vibe admin limits reset [OPTIONS] <NAME>

Arguments:
  <NAME>  The limit's name, as `vibe limits` lists them

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin retention`

```text
Set the retention period for future deletions, or put it back to its default: set, reset

Usage: vibe admin retention <COMMAND>

Commands:
  set    Set the retention period, in whole days from 1 to 365, for future deletions
  reset  Put the retention period back to its default, 30 days, for future deletions
  help   Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin retention set`

```text
Set the retention period, in whole days from 1 to 365, for future deletions

Usage: vibe admin retention set [OPTIONS] <DAYS>

Arguments:
  <DAYS>  The whole number of days, from 1 to 365

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin retention reset`

```text
Put the retention period back to its default, 30 days, for future deletions

Usage: vibe admin retention reset [OPTIONS]

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin resources`

```text
Every Resource of the installation, a page at a time, or one by name: its logins (never their values), whether it is served, its Grants and its place

Usage: vibe admin resources [OPTIONS] [NAME]

Arguments:
  [NAME]  One Resource by name, instead of the page of them

Options:
      --after <AFTER>  Only the Resources whose name comes after this one
      --limit <LIMIT>  How many at most (1 to 100; 100 without it)
      --json           Print exactly one JSON object on standard output
  -h, --help           Print help
```

### `vibe admin resource`

```text
Register a Resource, replace its logins, or change its description, owner and contact

Usage: vibe admin resource <COMMAND>

Commands:
  register  Register a Resource, its logins checked first. A database's passwords come from VIBE_RESOURCE_READ_PASSWORD, VIBE_RESOURCE_WRITE_PASSWORD and VIBE_RESOURCE_STRUCTURE_PASSWORD, never from the command line
  logins    Replace a Resource's logins: each member optional, `--no-write` and `--no-structure` remove one. Passwords come from the environment, as for `register`
  edit      Change a Resource's description, owner or contact
  location  Change a Storage Resource's directory: files are not moved, and the old directory's files stay where they are
  remove    Remove a Resource, with its Grants: `--yes` is needed
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin resource register`

```text
Register a Resource, its logins checked first. A database's passwords come from VIBE_RESOURCE_READ_PASSWORD, VIBE_RESOURCE_WRITE_PASSWORD and VIBE_RESOURCE_STRUCTURE_PASSWORD, never from the command line

Usage: vibe admin resource register [OPTIONS] --kind <KIND> --description <DESCRIPTION> --owner <OWNER> --contact <CONTACT> <NAME>

Arguments:
  <NAME>

Options:
      --kind <KIND>                      postgres or storage
      --description <DESCRIPTION>        What it is for
      --owner <OWNER>                    Whose it is
      --contact <CONTACT>                Whom to ask for access
      --host <HOST>                      The database's host (postgres)
      --port <PORT>                      The database's port (postgres)
      --database <DATABASE>              The database's name (postgres)
      --read-role <READ_ROLE>            The login the platform reads with (postgres)
      --write-role <WRITE_ROLE>          The login the platform writes with (postgres)
      --structure-role <STRUCTURE_ROLE>  The login the platform reads the structure with (postgres)
      --directory <DIRECTORY>            The directory, beneath the storage root (storage)
      --json                             Print exactly one JSON object on standard output
  -h, --help                             Print help

A database's passwords are read from VIBE_RESOURCE_READ_PASSWORD, VIBE_RESOURCE_WRITE_PASSWORD and VIBE_RESOURCE_STRUCTURE_PASSWORD, each beside its role, and are never printed.
```

### `vibe admin resource logins`

```text
Replace a Resource's logins: each member optional, `--no-write` and `--no-structure` remove one. Passwords come from the environment, as for `register`

Usage: vibe admin resource logins [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --host <HOST>                      The new host (an address change connects every login)
      --port <PORT>                      The new port
      --database <DATABASE>              The new database name
      --read-role <READ_ROLE>            A new read login, with its password in its variable
      --write-role <WRITE_ROLE>          A new write login, with its password in its variable
      --no-write                         Remove the write login
      --structure-role <STRUCTURE_ROLE>  A new structure login, with its password in its variable
      --no-structure                     Remove the structure login
      --json                             Print exactly one JSON object on standard output
  -h, --help                             Print help

A role's password is read from its variable (VIBE_RESOURCE_READ_PASSWORD, VIBE_RESOURCE_WRITE_PASSWORD, VIBE_RESOURCE_STRUCTURE_PASSWORD), never printed.
```

### `vibe admin resource edit`

```text
Change a Resource's description, owner or contact

Usage: vibe admin resource edit [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --description <DESCRIPTION>  The new description
      --owner <OWNER>              The new owner
      --contact <CONTACT>          The new contact
      --json                       Print exactly one JSON object on standard output
  -h, --help                       Print help
```

### `vibe admin resource location`

```text
Change a Storage Resource's directory: files are not moved, and the old directory's files stay where they are

Usage: vibe admin resource location [OPTIONS] --directory <DIRECTORY> <NAME>

Arguments:
  <NAME>

Options:
      --directory <DIRECTORY>  The new directory, beneath the storage root
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin resource remove`

```text
Remove a Resource, with its Grants: `--yes` is needed

Usage: vibe admin resource remove [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --yes...  Remove it: without this, nothing is asked
      --json    Print exactly one JSON object on standard output
  -h, --help    Print help
```

### `vibe admin grant`

```text
Give a person, a Group or everyone signed in access to a Resource, or change its level

Usage: vibe admin grant [OPTIONS] --access <ACCESS> <--group <GROUP>|--platform-group <NAME>|--user <ID>|--email <ADDRESS>|--everyone> <RESOURCE>

Arguments:
  <RESOURCE>

Options:
      --group <GROUP>          A Group, exactly as the company's directory names it
      --platform-group <NAME>  A Group of the platform, by its name (vibe groups lists them)
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: someone who has not signed in yet holds it from their first sign-in with it
      --everyone               Everyone who can sign in to the installation
      --access <ACCESS>        `structure`, `read` or `write`
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin revoke`

```text
Take a person's, a Group's or everyone's access to a Resource away

Usage: vibe admin revoke [OPTIONS] <--group <GROUP>|--platform-group <NAME>|--user <ID>|--email <ADDRESS>|--everyone> <RESOURCE>

Arguments:
  <RESOURCE>

Options:
      --group <GROUP>          A Group, exactly as the company's directory names it
      --platform-group <NAME>  A Group of the platform, by its name (vibe groups lists them)
      --user <ID>              A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>        A person, by their email address: someone who has not signed in yet holds it from their first sign-in with it
      --everyone               Everyone who can sign in to the installation
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin grants`

```text
The Grants of a Resource, or the Grants a person, an address, a Group or everyone holds

Usage: vibe admin grants [OPTIONS] <--resource <RESOURCE>|--group <GROUP>|--platform-group <NAME>|--user <ID>|--email <ADDRESS>|--everyone>

Options:
      --resource <RESOURCE>    The Resource whose Grants are listed
      --group <GROUP>          A Group whose Grants are listed
      --platform-group <NAME>  A Group of the platform whose Grants are listed
      --user <ID>              A person whose own Grants are listed, by user id
      --email <ADDRESS>        A person's Grants by email address, or the pending ones of it
      --everyone               Everyone's Grants
      --json                   Print exactly one JSON object on standard output
  -h, --help                   Print help
```

### `vibe admin group`

```text
The Groups of the platform: create, show, describe, members add and remove, remove

Usage: vibe admin group <COMMAND>

Commands:
  create    Make a Group of the platform, with no member
  show      A Group of the platform: its description, its members, and every entry that names it
  describe  Change a Group of the platform's description
  members   Add people to a Group of the platform, or take them out: from the next request on, what the Group holds is theirs, or no longer
  remove    Remove a Group of the platform, and with it every Grant, sharing, Contributors' entry and administrators' entry that names it
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin group create`

```text
Make a Group of the platform, with no member

Usage: vibe admin group create [OPTIONS] <NAME>

Arguments:
  <NAME>  Its name: 1 to 256 bytes, no control character

Options:
      --description <DESCRIPTION>  What it is for: at most 1,024 bytes
      --json                       Print exactly one JSON object on standard output
  -h, --help                       Print help
```

### `vibe admin group show`

```text
A Group of the platform: its description, its members, and every entry that names it

Usage: vibe admin group show [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --json  Print exactly one JSON object on standard output
  -h, --help  Print help
```

### `vibe admin group describe`

```text
Change a Group of the platform's description

Usage: vibe admin group describe [OPTIONS] --description <DESCRIPTION> <NAME>

Arguments:
  <NAME>

Options:
      --description <DESCRIPTION>  What it is for: at most 1,024 bytes; empty for none
      --json                       Print exactly one JSON object on standard output
  -h, --help                       Print help
```

### `vibe admin group members`

```text
Add people to a Group of the platform, or take them out: from the next request on, what the Group holds is theirs, or no longer

Usage: vibe admin group members <COMMAND>

Commands:
  add     Add people to the Group
  remove  Take people out of the Group
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### `vibe admin group remove`

```text
Remove a Group of the platform, and with it every Grant, sharing, Contributors' entry and administrators' entry that names it

Usage: vibe admin group remove [OPTIONS] <NAME>

Arguments:
  <NAME>

Options:
      --yes...  Remove it: without this, nothing is asked
      --json    Print exactly one JSON object on standard output
  -h, --help    Print help
```

### `vibe admin group members add`

```text
Add people to the Group

Usage: vibe admin group members add [OPTIONS] <--user <ID>|--email <ADDRESS>> <NAME>

Arguments:
  <NAME>

Options:
      --user <ID>        A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>  A person, by their email address: someone who has not signed in yet is kept by the address until they do
      --json             Print exactly one JSON object on standard output
  -h, --help             Print help
```

### `vibe admin group members remove`

```text
Take people out of the Group

Usage: vibe admin group members remove [OPTIONS] <--user <ID>|--email <ADDRESS>> <NAME>

Arguments:
  <NAME>

Options:
      --user <ID>        A person, by their user id (vibe whoami shows it)
      --email <ADDRESS>  A person, by their email address: someone who has not signed in yet is kept by the address until they do
      --json             Print exactly one JSON object on standard output
  -h, --help             Print help
```

### `vibe admin directory-groups`

```text
The directory's Groups the platform has been told of, by name then id, each with the id a Grant or a list names it by

Usage: vibe admin directory-groups [OPTIONS]

Options:
      --query <TEXT>  Only the Groups whose name, address or id holds this text, letter case ignored
      --json          Print exactly one JSON object on standard output
  -h, --help          Print help
```


## Every command and the exit codes

```text
Usage: vibe [COMMAND]

Commands:
  serve          Serve Applications, each on <name>.<domain>, and the platform's API on api.<domain>. The platform database is named by VIBE_DATABASE_URL, the installation's key is VIBE_SECRET_KEY
  setup          Print the setup credential, good for 24 hours for connecting OIDC once (vibe admin connect-oidc). The platform database is named by VIBE_DATABASE_URL
  mcp            Serve the Builder's commands over MCP on standard input and output
  admin          Commands for Platform administrators: connect OIDC, see and disable Applications, read the Operation log, and keep the outbound hosts, the Resources and their Grants
  sign-in        Sign the tool in to an installation, and keep its credential in your own configuration folder
  sign-out       End the tool's credential at the installation and remove it from this machine
  whoami         Who the tool is signed in as: the User, their Groups, the installation
  capabilities   Show bundled SDK support, local simulation, installation limits and your Resource access
  resources      Every registered Resource: its description, your Access level, and whom to ask
  groups         The Groups of the platform, by name, with their descriptions: the Groups Platform administrators keep here, which can be named where access is given
  outbound       The hosts Applications may call, as the Platform administrators listed them, and who added each
  secrets        List an Application's Secret names, destinations and schemes
  jobs           Run, schedule and manage your own Jobs
  limits         The limits of every request here (its time, CPU, memory, calls, response and statements), each with its unit and default, and who set it
  retention      The retention period for future deletions: 30 days by default, and who set the period now
  applications   The Applications you contribute to and those shared with you: name, description, address, and which is which
  show           An Application: its address, serving Version, Contributors and whom it is shared with
  share          Share the Application: let people, Groups or everyone signed in open it (--user, --email, --group, --everyone; each as often as needed)
  unshare        Stop sharing the Application with people, Groups or everyone
  contributors   Change who maintains the Application: vibe contributors add|remove
  pull           Pull a Resource's structure into the project, as a typed Drizzle definition (resources/<name>/schema.ts) and its link (resources/<name>/index.ts)
  new            Make a new Application with a simple page or a Vite and TypeScript frontend
  sdk            Manage the project's SDK
  check          Check whether the project will deploy: its Manifest, its Resources, its migrations, its types and whether it loads, every problem with its fix
  generate       Generate the next migration from src/db/schema.ts into migrations/, stopping before one that destroys data
  docs           Browse or search the offline Builder reference bundled with this tool
  deploy         Deploy the project: build it on this machine from its last commit, check it, and send it as the Application's new Version, which goes live at its address
  clone          Check out an Application's hosted Git history in a new directory
  source-target  Preview the hosted Git destination and confirmation. Ask the Builder before each upload
  push           Publish committed HEAD for Contributors without deploying
  pushes         List the latest 50 signed-in pushes, newest first
  versions       The Application's Versions: each one's commit, when and by whom it was deployed, and which one serves
  drift          Compare the serving Version with the last pull of each shared database
  delete         Delete an Application. Ask the Builder first
  go-back        Serve an earlier Version again, at once: the one before the serving Version, or --to <number>. Migrations are not undone
  logs           What the Application printed and the errors it did not catch, request by request; --follow prints new entries as they come
  request        Run the project on this machine, beside a private Postgres with an empty stand-in of each pulled Resource, and send it one request as a test User of vibe.dev.json (--as builder, --as outsider, ...)
  dev            Keep the project running on this machine and serve it to your browser at http://<name>.localhost:7480/, as the test User you choose there; rebuilt when the project changes, until interrupted
  local          The project's local runs: what they recorded (operation-log, change-history), and reset, which starts the local databases over
  help           Print this message or the help of the given subcommand(s)

Options:
  -V, --version  Print the version and the execution core, and exit
  -h, --help     Print help

Exit codes:
  0  done
  1  failed: the installation cannot be reached, it answered something unexpected, or a file cannot be read or written
  2  the command line is wrong
  3  refused, or waiting for the Builder: the platform said no, or the next step is a person's (the message says whose and what)
  4  not signed in (no credential, or one that expired or was signed out): run vibe sign-in, then the command again

With --json, standard output is one JSON object; a command that does not end with 0 prints { "error": { "reason", "message" } } there.
```

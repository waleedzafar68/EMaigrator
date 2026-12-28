# Microsoft 365: connect a mailbox

EMaigrator signs in to Microsoft Graph as an app of your own organization. There is no shared app: you
register one, and you can delete it after the migration.

## Register the app

1. Open the Microsoft Entra admin center, then App registrations, then New registration.
2. Open API permissions, choose Microsoft Graph, then **Application permissions**, and add **`Mail.ReadWrite`**.
   Add nothing else. EMaigrator does not send mail over Graph and does not need the permission to send.
3. Decide before you click: **Grant admin consent** lets the app open **every mailbox** of the tenant.
   - You want a limit: do not click it. First read "Limit which mailboxes the app can touch" on the page
     [Microsoft 365 (Graph)](https://emaigrator.com/docs/connectors/microsoft-365/), and give the app its access
     as that page says. Then go on with step 4.
   - Every mailbox is fine: click **Grant admin consent** for the tenant.
4. Open Certificates & secrets and make a new client secret. Copy its **Value** at once, not its Secret ID:
   the page shows it only one time.

## Fill in the connection

The web app asks for these values. In a profile file they are the `settings` of a side with
`"provider": "graph"` and `"auth": "GraphAppOAuth"`.

| Key | Value |
|---|---|
| `tenantId` | Directory (tenant) ID, or a domain name of the tenant |
| `clientId` | Application (client) ID |
| `accountEmail` | Address of the mailbox |

The client secret is not a setting, and a profile file with a secret in it is refused. The command line takes
the secret from `EMAIGRATOR_SECRET_FROM` or `EMAIGRATOR_SECRET_TO`, or asks for it. Access tokens stay in
memory. The secret and the tokens are never logged.

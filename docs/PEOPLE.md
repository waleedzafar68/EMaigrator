# People

Everyone with an account can see, change, run, cancel and delete all migrations, also those with a stored password. So they
can copy those mailboxes to another place. Invite only people whom you trust with that mail.

Admins can also invite and remove people. The first account is an admin.

## Invite a person

1. If a sign-in service such as Cloudflare Access stands in front of EMaigrator, add the person there first.
2. Open **People** in the side bar, type the email address, and press **Make invite link**.
3. Send the link yourself. It is valid for 7 days and only for that address.

The list shows accounts only. A link that is not used yet is not in it, and you cannot withdraw it by itself. It ends after 7 days.

## Make a second admin

Press **Make admin** beside the person, then confirm. Do this early. You cannot remove yourself or end your own admin right; only another admin can.

To end the admin right of another person, press **End admin right** beside them, then confirm. Unused invite links that they made keep working.

## Remove a person

1. Press **Remove** beside the person, then **Remove** again to confirm.
2. If a sign-in service such as Cloudflare Access stands in front of EMaigrator, remove the person there too. It has its own list of people.

What happens:

- They are signed out at once.
- Their password and every link made for their address stop working.
- Links that they made for others and that are not used yet stop working too. Make new ones for these people.
- Their migrations stay and go on. No mail is sent when one of them ends, because it would go to the person who made the migration.

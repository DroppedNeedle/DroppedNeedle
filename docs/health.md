# Health

Settings > Health lists what is wrong right now, worst first. Admins also see one mark in the header. A new broken problem shows a red button ("1 needs you", "2 need you"), and a new warning shows an amber button ("1 to look at"). Opening the popover once, or visiting Settings > Health, marks the current problems seen for that admin in this browser. After that the button calms to a quiet bell with a small severity dot (red for broken, amber for warning, blue for information) while any problem remains open. The popover lists the worst three problems with a New badge for unseen rows, direct Fix links and a link to Settings > Health. Count changes on an already-seen problem stay quiet; a brand-new or resolved-then-returning problem brings the loud button back. Information-only problems start as the quiet bell, and the mark is hidden when all is well. Other people see only the dot for outside services, as before.

The list is worked out from what the server already knows. It never calls an outside service. Folder checks that do not answer within two seconds are left out of that answer and tried again a minute later, so a dead network share never holds the page.

## Needs you

- **Saved settings don't read.** A stored settings section cannot be opened, usually after the key file changed. The work it controls waits. Open its settings page and save it again.
- **A background job keeps failing.** A loop has failed for ten minutes or stopped. Settings > Health > Diagnostics shows its last error code; the server log has the detail.
- **A download client isn't answering.** It is on and set up, and its last check failed. Check that it runs and that its address is right under Settings > Sources.
- **Deemix isn't signed in to Deezer.** Deemix is on and answering, but lost its Deezer sign-in. Sign in again on Deemix's page.
- **A download client's downloads folder can't be used.** The folder is not there, cannot be written, or overlaps another folder. Check the container's mounts and the client's path under Settings > Sources.
- **The recycle bin can't be used.** Removals and upgrades wait. Library Management shows why, and "Use this folder" when you moved the bin on purpose.
- **The import folder can't be used.** It is not there, cannot be written, or overlaps another folder. See Settings > Library.
- **File changes need you.** A tag, cover or file move stopped part way. Library Management lists them.
- **The data disk is nearly full.** Backups and uploads are refused. Free some space.
- **The nightly backup fails.** It found the database damaged, or has no room. See [Backups and restore](backups-and-restore.md).

## Worth a look

- **Jobs failed today.** Queued jobs that failed for good in the last 24 hours, by kind.
- **Audio health needs attention.** Counts tracks flagged by Audio Health forensics (corrupt FLAC MD5 checksums, unreadable files, suspect transcodes, or 30-day playback failures), linking directly to **Library Management > Audio health**. Admins can group findings by album, re-measure individual files, or dismiss accepted findings so resolved issues clear from the alert count.
- **A download client is on but not set up.**
- **A disk is running low.** Free space on one of the folders the server writes (data, config, temp, imports, library, recycle bin, downloads or the import folder) has dropped below its threshold. The row shows the folder path, free and total space and the filesystem kind. The temp disk is `TMPDIR` (default `/tmp`), used for stream transcode spools and SQLite temporary files; in containers it often sits on a small `tmpfs` or the container layer, and can be moved by setting `TMPDIR`. See [Disk space](troubleshooting.md#disk-space) and [Environment variables](configuration.md#environment-variables).
- **No nightly backup for two days** while nightly backups are on.
- **Couldn't check.** A folder check (the recycle bin, the import folder, the publish journal, the backups folder) did not answer within two seconds, a disk could not be read, or failed jobs could not be counted, so the list may be missing rows. Rows from the last answer are marked "last known". A dead network share is the usual cause.
- **The database is in memory.** The database sits on a memory-backed folder (`tmpfs` or `ramfs`, such as a Docker `tmpfs` mount or an Unraid pool name that does not exist), so nothing survives a restart. Move it to a real disk: see [Storage and permissions](configuration.md#storage-and-permissions).

## For your information

- **An outside service isn't answering.** MusicBrainz, Last.fm and the like. The server retries by itself.

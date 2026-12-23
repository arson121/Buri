# Launcher save backups

The active save tree is `<data>/7952987A/saves`. The launcher leaves the
adjacent storage, settings, and shader cache alone. Changing the data folder
changes which backups the launcher shows.

## Storage and recovery

A new backup lives in `<data>/7952987A/saves-backup-v1-<Unix nanoseconds>/`.
Its `saves/` directory contains the entire previous tree. Its `backup.json`
records the directory ID, reason and number of readable story slots. Older
`saves-backup-<Unix nanoseconds>/` directories contain the tree directly.
The launcher can restore both layouts.

The launcher never deletes a backup.

Manual backups and launcher updates copy into a temporary directory on the
save volume. Updates take a snapshot after package verification, before
installing files. A backup error stops installation. An absent active tree
requires no backup.

Import and restore stage and validate the replacement before moving the
active directory into its backup. The launcher then renames the complete
staged tree into place. If that rename fails, the launcher moves the backup
back. If the rollback also fails, the error identifies the retained copy.
Each rename is atomic. A power loss between renames can leave the active
path absent. Saves then names the latest backup whose recorded slots can all be
read, and the player can restore it before playing.

Import runs only while the active tree holds no container at all, readable or
not. The launcher checks this for the preview and again right before the
active directory is moved away.

## Other folders

A new release unpacked into another folder starts with a data folder of its
own. Saves lists the folders this launcher used before, those of other
launcher copies nearby or named in a launcher configuration, and the known
LarpCity folders. Only fixed drives are searched. The picked folder can be on
any drive and is answered before the search. A folder used before is always
listed with its path, but not opened on a network or removable drive.

The page counts and dates only the slots of the profile and configuration the
game uses, and names the number of others. The all-zero configuration counts
while the game has none of its own, because the game copies it at its start.

**Use this folder** changes only `dataDir`. Before the change the folder must
have a readable story save that the game shows, and `saves`, the profile, the
configuration and one container must accept a test file. The launcher stays
busy until the setting is written. If that fails, it keeps the old folder. No
save is copied or moved.

## UI integration

Use the typed functions in `launcher/src/api/saves.ts`. Dates are Unix
seconds. Treat labels, paths and reasons as plain text. Pass the preview
unchanged to `importSaves` after confirmation. It compares the current and
staged inventories again before swapping. Slot identity includes the profile,
title and container name, across both legacy and versioned formats.
Restore replaces the entire tree. Keep the returned backup ID for
undo. A null ID means there was no previous tree.

The pre-redesign `import_saves` command follows the same rule and returns a
message for existing callers. Use `import_save_slots` for the
Saves page and first-run import.

# What differs between two computers

```sh
osmosis compare -- koppi run main --    # ~/dev here and ~/dev there
osmosis compare -- ssh box
osmosis compare --all -- ssh box        # each file, and what was not looked at
```

What is after `--` starts a program on the other computer, where `osmosis` must be installed. It only reads, on both
computers, and does not write the index of git either. It ends with 0 when all is the same, with 1 on a difference
and with 2 on an error. An answer that is cut off is an error, never an empty computer.

## What it compares

- **Git project**: the branch, HEAD, all branches, tags and the stash, and the files that are not as in the commit:
  changed, new, deleted, and `.env*` also when git ignores them. The rest that git ignores is left out. For a
  commit that both have, it says which computer is newer.
- **Other files**: all, together by the directory right below `~/dev`. Not `node_modules`, `target` and the like.

A file with the same size and time is taken as the same. For all others the content decides, by SHA-256.

## What it does not compare

Linked worktrees and submodules, and projects that git cannot read, are listed as "not compared". A project inside
of a project is only a note.

A file that changes while it runs can show up as a difference. Run it again.

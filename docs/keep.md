# Versions of everything

`git-home` (`~/dev/git-home`) pushes the commits of all own projects to the own git server. What is not committed is
not in it. `osmosis keep` makes a version of that too: a timer runs it every five minutes, for all git projects in
`~/dev`, whoever changed them, and then `git-home`, which sends the versions along.

| Command | Does |
|---|---|
| `osmosis keep` | Commits the files as they are now, also new ones, to `refs/keep/<computer>/main` in the project |
| `osmosis unkept` | Lists the directories in `~/dev` that are in no git project: these have no versions |

`keep` does not touch the branch, the index or the files, runs no hooks, and makes nothing when nothing changed.
It remembers in `~/.cache/osmosis/keep` what it saw last, and leaves a project without a change alone: `git add` would set
the time of all objects of its uncommitted files again, and Syncthing would send these to the other computers each time.
What git ignores is not kept, and new files above 20 MB and projects inside without a commit are left out and named.

## Get something back

```sh
git log refs/keep/main/main                                # the versions; the first "main" is the computer
git diff refs/keep/main/main~3 -- src                      # what changed since
git restore --source=refs/keep/main/main~3 -- src/file.rs  # take a file from there
```

A linked worktree has `refs/keep/<computer>/worktree-<name>`.

`git push` does not send these versions, but `git push --mirror` does: they can have secrets that were never
committed. `git log --all` shows them.

## On the server

`git-home` pushes `refs/keep/` of its own projects as it is. From another computer:

```sh
git fetch git-home:<user>/<project> 'refs/keep/*:refs/keep/*'
```

Clones of other people's projects are not on the server. Their versions are only on this computer.

## Not solved yet

- Nothing removes old versions.

## Install

`scripts/build.sh` builds a static program in Podman; `test`, `clippy` and `fmt` check it. `scripts/install.sh` installs
it with its timer on this computer. In a koppi the recipe does that (`~/dev/koppi-recipe`).

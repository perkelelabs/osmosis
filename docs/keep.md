# Versions of everything

An agent can forget to commit, and more often to push. `tandem` does not: a timer runs it every five minutes, for
all git projects in `~/dev`, whoever changed them.

| Command | Does |
|---|---|
| `tandem keep` | Commits the files as they are now, also new ones, to `refs/keep/<computer>/main` in the project |
| `tandem push` | The same, and sends all branches, tags and kept versions to the git service |
| `tandem unkept` | Lists the directories in `~/dev` that are in no git project: these have no versions |

`keep` does not touch the branch, the index or the files, runs no hooks, and makes nothing when nothing changed.
What git ignores is not kept, and new files above 20 MB are left out and named.

## Get something back

```sh
git log refs/keep/main/main                                # the versions; the first "main" is the computer
git diff refs/keep/main/main~3 -- src                      # what changed since
git restore --source=refs/keep/main/main~3 -- src/file.rs  # take a file from there
```

A linked worktree has `refs/keep/<computer>/worktree-<name>`.

`git push` does not send these versions, but `git push --mirror` does: they can have secrets that were never
committed. `git log --all` shows them.

## The git service

Any computer with SSH and git. Its address is in `~/.config/tandem/service`, for example `data-1:git`. A project
gets a bare repository there at the first push. Each computer writes only below `refs/computers/<computer>/`, so
two computers never meet and a push is never refused. The repository keeps what a branch was before a force push
or a deletion (`git reflog` there).

It does not replace GitHub, which has the work for others. **There is no service yet** (2026-12-26): the versions are
on the disk of the project, and go with it when the disk is lost.

## Not solved yet

- Nothing removes old versions.
- A computer that can write to the service can also delete there. The log of the refs has it still, but a data
  computer should allow only pushes.

## Install

`scripts/build.sh` builds a static program in Podman, and `scripts/install.sh` installs it with its timer for the
user. `scripts/build.sh test`, `clippy` and `fmt` check it.

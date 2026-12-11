# Freeze the approved protocol

The AI drafts the tests. People review and approve them. A **freeze** records that approval:
an annotated git tag on the approved commit. Runs then record the tag, so a reviewer can see
that the evidence came from exactly the protocol that was approved.

## The flow

1. The AI assistant drafts requirements and tests on a branch.
2. People review the pull request, run the tests in the app and sign the manual steps.
3. Merge it.
4. On the merge commit, freeze it:

   ```sh
   rigel protocol freeze . --tag protocol-v1 --message "approved by QA, ticket 123"
   ```

   Rigel refuses, and tells you why, unless the tree is clean, the tag is new, the project
   validates and every requirement has a test. It does not push anything.
5. Push the tag yourself: `git push origin refs/tags/protocol-v1`.
6. On GitHub, add a **tag protection rule** (or a ruleset) for your freeze tag names, and
   publish a release from the tag. Now nobody can move or delete the tag quietly.
7. Run the protocol. The evidence records the tag; the report starts with
   **Frozen protocol: protocol-v1**.

AI assistants can read the freeze status but cannot freeze: the freeze is the human approval.

## See where you stand

```sh
rigel protocol status .
```

prints `Frozen: protocol-v1`, or `Changed since protocol-v1: 2 files` with the files, or
`Never frozen`. The Requirements screen in the app shows the same line and has a **Freeze...**
button.

## Make a run require it

```sh
rigel protocol run . --env qa --tester "Ada" --require-frozen
```

refuses to run when the commit has no freeze tag, the tree is not clean, or protocol files changed since the tag. Without the flag the run goes ahead and the
report says **Not frozen: this commit has no freeze tag**, with the latest tag and the files
changed since it.

## What the tag holds

The tag message has a marker line (`Rigel-Protocol-Freeze: 1`), the number of requirements and
tests, and a SHA-256 over `requirements.toml` and the test files. Only annotated tags with the
marker count as a freeze. Freezing and the status run `git` in the project, so the project
must be trusted (`rigel trust`).

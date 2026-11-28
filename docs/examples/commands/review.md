---
description: review the uncommitted changes before a commit
---
Run `git diff HEAD` and perform a strict pre-commit code review of what it shows. Analyze:

1. Correctness and potential bugs or regression risks.
2. Missing error handling, unsafe unwraps, or edge cases.
3. Code quality, performance, and best practices.

If the diff is empty, say there is nothing to review.

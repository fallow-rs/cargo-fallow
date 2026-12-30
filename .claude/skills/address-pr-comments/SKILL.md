---
name: address-pr-comments
description: Triage and address GitHub pull request review feedback for cargo-fallow, then implement confirmed fixes. Use when inspecting PR comments, requested changes, or unresolved review threads.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Address pull request comments

Use GitHub review metadata together with the local checkout.

1. Fetch PR metadata and review threads. Confirm the local branch matches the
   PR head SHA.
2. Verify each comment against the code at the PR head before changing any
   file. Trace the call sites for every "this can fail" claim and reproduce
   behavioral claims with a command or minimal test.
3. Sort each comment into one group:
   - **Act on**: verified defect or contract violation. Only these change
     code.
   - **Consider**: valid trade-off that changes scope or design. Ask the
     owner.
   - **Noted**: true observation that needs no change now.
   - **Dismissed**: incorrect, style preference, or missing context. Give one
     factual reason.
4. Implement each `Act on` fix cleanly, one comment at a time.
5. Run the relevant tests and `hk run pre-commit --all`.
6. Draft one concise reply per thread for the owner to approve. Never post a
   public reply or resolve another person's thread without approval. Lead
   with the fix and commit SHA.
7. Summarize each group, with the factual reason for every `Dismissed` item.

Follow `AGENTS.md`: signed commits (`git commit -S -s`), conventional
prefixes, no em-dashes, and no AI attribution.

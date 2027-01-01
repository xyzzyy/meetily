Related issue: None (split from #197)

## Description

Two hook test files contain the same fake timer setup. This change moves it to `tests/helpers/fake-timers.ts`. It also adds one test that shows that a BlockNote save does not start a second legacy summary save. Test changes only.

## Verification

`bun test` with the staging sources: `meeting-details-refresh.test.tsx` 11 pass; `summary-generation.test.tsx` 23 pass. `npx tsc --noEmit` reports no errors. macOS.

## Risks and limitations

#93, #99 and #282 also change these test files.

Created with Claude Sonnet 5.6 in T3 Code.

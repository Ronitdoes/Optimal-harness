# Harbor Ledger Runbook

Constraint C-8A1D: this is the Harbor Ledger Runbook.

## Commands

- `harbor-ledger.cmd add 12.34 USD Coffee`
- `harbor-ledger.cmd list`
- `harbor-ledger.cmd total USD`
- `harbor-ledger.cmd runbook`
- `harbor-tests.cmd`

## Storage

Entries are JSONL in `harbor-ledger-data.jsonl`, or in `%HARBOR_LEDGER_FILE%` when set. Each line has amount, currency, and note fields.

## Validation

Amounts must be non-negative decimal numbers with at most three fractional digits. Supported currencies are USD, EUR, and GBP. Notes are limited to letters, digits, spaces, dot, underscore, comma, and hyphen.

## Failure handling

Invalid input returns nonzero codes: 2 usage, 3 amount, 4 currency, 5 note, 6 storage. Missing storage is treated as an empty ledger for list and total.
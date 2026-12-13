"""Generates a deterministic ~100-page financial table benchmark HTML document."""

from pathlib import Path

ROW_COUNT = 2600


def generate_html(rows: int = ROW_COUNT) -> str:
    body_rows = []
    running_balance = 1_250_000.00
    for i in range(1, rows + 1):
        delta = ((i * 7919) % 9500) / 10.0 - 420.0
        running_balance += delta
        kind = "CREDIT" if delta >= 0 else "DEBIT"
        body_rows.append(
            f"<tr>"
            f"<td>TX-{i:06d}</td>"
            f"<td>2026-{(i % 12) + 1:02d}-{(i % 28) + 1:02d}</td>"
            f"<td>Account Settlement Batch #{(i % 97) + 1:03d}</td>"
            f"<td>{kind}</td>"
            f"<td class='num'>{delta:,.2f}</td>"
            f"<td class='num'>{running_balance:,.2f}</td>"
            f"</tr>"
        )

    rows_html = "\n".join(body_rows)
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>FY2026 Financial Ledger</title>
  <style>
    @page {{
      size: A4 landscape;
      margin: 18mm 14mm 18mm 14mm;
      @top-left {{ content: "FY2026 General Ledger"; font-size: 8pt; color: #6b7280; }}
      @top-right {{ content: "CONFIDENTIAL"; font-size: 8pt; color: #b91c1c; }}
      @bottom-center {{ content: "Page " counter(page) " of " counter(pages); font-size: 8pt; }}
    }}
    body {{ font-family: sans-serif; font-size: 8.5pt; color: #111827; margin: 0; }}
    h1 {{ font-size: 16pt; margin: 0 0 10pt 0; }}
    table {{ width: 100%; border-collapse: collapse; }}
    thead {{ display: table-header-group; }}
    tr {{ break-inside: avoid; }}
    th {{
      background: #1f2937;
      color: #ffffff;
      text-align: left;
      padding: 5pt 6pt;
      font-size: 8pt;
    }}
    td {{ border-bottom: 0.5pt solid #e5e7eb; padding: 4pt 6pt; }}
    tbody tr:nth-child(even) {{ background: #f9fafb; }}
    .num {{ text-align: right; font-variant-numeric: tabular-nums; }}
  </style>
</head>
<body>
  <h1>FY2026 Audited Financial Ledger ({rows:,} Entries)</h1>
  <table>
    <thead>
      <tr>
        <th>Transaction ID</th>
        <th>Date</th>
        <th>Description</th>
        <th>Type</th>
        <th class="num">Amount (USD)</th>
        <th class="num">Balance (USD)</th>
      </tr>
    </thead>
    <tbody>
      {rows_html}
    </tbody>
  </table>
</body>
</html>
"""


if __name__ == "__main__":
    out = Path(__file__).parent / "02_financial_report.html"
    out.write_text(generate_html(), encoding="utf-8")
    print(f"Wrote {out} ({out.stat().st_size:,} bytes)")

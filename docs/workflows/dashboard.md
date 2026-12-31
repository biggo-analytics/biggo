# Interactive reports

Run `biggo dashboard docs/data/sales.csv sales.html` and open the resulting file in a browser with JavaScript enabled. Choose **region** and **qty** to see the units sold per region. The source column order determines the initial label and measure. Select **Row number** to keep individual observations separate.

The report offers bar and line charts, a table, label search, ordering and a choice of measures. Labels are grouped by exact text. The line connects the visible groups in their displayed order. Each page has up to 16 groups. The summary includes every matching group across all pages and averages individual values. The search ignores case. Blank numeric cells do not contribute to totals or counts.

The input must be a UTF-8 CSV with a header, unique nonempty column names, 1–64 columns and up to 10,000 data rows. The file size limit is 8 MiB. At least one column must contain finite decimal numbers with optional empty cells. Larger sources can be filtered and aggregated with Biggo before writing a smaller CSV. The browser computes summaries with floating-point numbers and displays up to eight significant digits. Use Biggo decimal arithmetic for exact accounting.

Use a new destination filename. The HTML file embeds **every input row and column**, including data hidden by a filter. Remove sensitive data before generating a report you intend to share. No external assets, network connection or running service are required.

Numeric columns may use Unicode decimal digits, including Thai digits. The
labels retain their original spelling. Label filtering uses Unicode canonical
normalization and the browser's locale for lowercasing. When available,
`Intl.Segmenter` keeps combining marks and joined emoji together in short
axis labels. Try `biggo dashboard docs/workflows/sales-th.csv thai.html`
and select เมือง and จำนวน.

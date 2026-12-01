function openaiCost(report) {
  let total = 0;
  for (const bucket of report.data) {
    if (!Array.isArray(bucket.results)) return null;
    for (const { amount } of bucket.results) {
      if (amount?.currency !== "usd" || !Number.isFinite(amount.value)) return null;
      total += amount.value;
    }
  }
  return total;
}

function claudeCost(report) {
  if (!report.data_refreshed_at) return null;
  let cents = 0;
  for (const { cost } of report.data) {
    if (cost?.currency !== "USD" || typeof cost.amount !== "string" || !/^\d+(\.\d+)?$/.test(cost.amount)) return null;
    cents += Number(cost.amount);
  }
  return cents / 100;
}

function costWindow(source, label, readCost) {
  if (source?.status !== "ready") return null;
  try {
    const report = JSON.parse(source.text);
    if (!Array.isArray(report.data) || report.has_more !== false) return null;
    const used = readCost(report);
    return Number.isFinite(used) && used >= 0 ? { label, used, unit: "美元" } : null;
  } catch {
    return null;
  }
}

function refresh({ sources }) {
  const windows = [
    costWindow(sources?.openai, "OpenAI 本月", openaiCost),
    costWindow(sources?.claude, "Claude 本月", claudeCost)
  ].filter(Boolean);
  return { quota: windows.length ? { windows } : null };
}

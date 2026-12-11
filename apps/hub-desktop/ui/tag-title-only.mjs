// タグの詳細にある「題名のみ」の行（ゲートつき・R-18）。題名と印だけを出し、本文・抜粋・画像は持たない。
// 窓は行を読むだけで、開けるのは年齢確認のいらない記事とスレッドだけ。
const KIND_LABELS = { articles: "記事", threads: "スレッド", videos: "動画" };
const DETAILS = { articles: "article", threads: "thread" };

export function tagTitleOnlyCard(row) {
  const adult = row?.reason === "adult";
  const detail = !adult && row?.id ? DETAILS[row.kind] ?? null : null;
  return {
    title: String(row?.title ?? ""),
    badge: adult ? "18" : "ゲート",
    meta: [KIND_LABELS[row?.kind] ?? ""].filter(Boolean),
    open: detail ? { name: detail, ids: [row.id] } : null,
  };
}

export function tagTitleOnlyRows(data) {
  return Array.isArray(data?.titleOnly) ? data.titleOnly.filter((row) => row && typeof row.title === "string" && row.title) : [];
}

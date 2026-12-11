/*
 * 古い /v2 つきの道を受け付けるための互換（2026-11-16）。
 *
 * Hub の道に /v2 は無い。ただし、連合・ピア・デスクトップ・保存済みの本文・共有リンクの相手が、
 * まだ /v2 つきの道を送ってくることがある。受け取る側は /v2 なしを正とし、/v2 つきも受け付ける。
 * こちらから出す値は /v2 なし。
 *
 * - "/v2" は "/"、"/v2/a" は "/a"、"/v2?x=1" は "/?x=1"、"/v2#h" は "/#h" になる。
 * - "/v2beta" や "/x/v2" など、先頭が /v2 の区切りでないものはそのまま。
 *
 * 署名・ハッシュに含まれる値（連合の目録の path、研究 fork の href）は、受け取った値を書き換えず、
 * この関数で比べるだけにする。書き換えると相手の署名・ダイジェストと合わなくなる。
 *
 * **ここに "use client" を書かない。** Next にも TypeScript にも依存しない純粋な関数（.mjs のままにする理由）。
 */
export function withoutV2Prefix(path) {
  if (typeof path !== "string") return path;
  const match = /^\/v2(\/[^]*|[?#][^]*)?$/.exec(path);
  if (!match) return path;
  const rest = match[1] ?? "";
  return rest.startsWith("/") ? rest : `/${rest}`;
}

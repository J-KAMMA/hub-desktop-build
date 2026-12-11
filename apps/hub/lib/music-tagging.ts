import { musicGenreCategoryLabel, musicGenreLabel } from "@/lib/music-catalog";

export type MusicTagKind = "genre" | "era" | "language" | "region" | "mood" | "scene" | "tempo" | "feature" | "instrument" | "theme";
export type MusicTagSignal = {
  tag: string;
  kind: MusicTagKind;
  confidence: number;
  source: "metadata" | "rule" | "behavior";
};

/*
 * 絞り込みの欄に並ぶ、固定のタグの語彙（2026-12-03）。タグはジャンル（目録の値）・言語・年代だけ
 * （所有者決定：推測のタグ＝気分・場面・主題・楽器・特徴・速さ・地域は付けない）。固定の語は言語の2つで、
 * 画面翻訳の抽出（scripts/ui-i18n/extract.mjs）に見せるためここに置く。年代（例: 1980年代）は型で拾う。
 */
export const MUSIC_TAG_LABELS = ["日本語", "英語"] as const;

type TaggableMusic = { title: string; artist: string; description?: string; genre: string; year: number; tags?: string[] };

/*
 * 画面（チップ・曲のタイル）に出すタグの下限（2026-12-03、所有者「タグがおかしい」）。
 * これ未満の信号は内部の推薦（ラジオ・おすすめ）だけが使い、画面にもタグ検索にも出さない。
 */
export const MUSIC_TAG_MIN_CONFIDENCE = .7;

const MUSIC_LANGUAGE_TAGS: ReadonlySet<string> = new Set(["日本語", "英語"]);
const MUSIC_ERA_TAG = /^\d{4}年代$/u;

/* 言語と年代はハッシュタグではなく、絞り込みの別の欄（言語・年代）に出す。 */
export type MusicTagGroup = "language" | "era" | "tag";
export function musicTagGroup(tag: string, kind?: MusicTagKind): MusicTagGroup {
  if (kind === "language" || MUSIC_LANGUAGE_TAGS.has(tag)) return "language";
  if (kind === "era" || MUSIC_ERA_TAG.test(tag)) return "era";
  return "tag";
}

/** 曲のタイルに出すタグ。確度が下限以上で、言語・年代を除く。 */
export function displayMusicTags(work: { tags?: string[]; tagSignals?: MusicTagSignal[] }, limit = 2): string[] {
  const names = work.tagSignals?.length
    ? work.tagSignals.filter((item) => item.confidence >= MUSIC_TAG_MIN_CONFIDENCE && item.kind === "genre").map((item) => item.tag)
    : (work.tags ?? []).filter((tag) => musicTagGroup(tag) === "tag");
  return [...new Set(names)].slice(0, limit);
}

function signal(tag: string, kind: MusicTagKind, confidence: number, source: MusicTagSignal["source"] = "rule"): MusicTagSignal {
  return { tag, kind, confidence: Math.max(0, Math.min(1, confidence)), source };
}

/*
 * 付けるのは、目録の値から言い切れるものだけ：ジャンル、年代（公開年）、言語（題名・歌手の文字）。
 * 題名の語から気分・場面・楽器などを当てる規則と、速さの既定値は持たない。
 */
export function inferMusicTagSignals(work: TaggableMusic): MusicTagSignal[] {
  const genre = musicGenreLabel(work.genre);
  const category = musicGenreCategoryLabel(genre);
  /* year 0 = unknown: no era tag rather than a wrong one. */
  const decadeLabel = work.year >= 1000 ? `${Math.floor(work.year / 10) * 10}年代` : "";
  const nameText = `${work.title}${work.artist}`;
  const tags: MusicTagSignal[] = [
    signal(category, "genre", 1, "metadata"),
    ...(genre !== category ? [signal(genre, "genre", .98, "metadata")] : []),
    ...(decadeLabel ? [signal(decadeLabel, "era", 1, "metadata")] : []),
  ];
  if (/[\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Han}]/u.test(nameText)) tags.push(signal("日本語", "language", .82));
  else if (/[a-z]/iu.test(nameText)) tags.push(signal("英語", "language", .7));
  return [...new Map(tags.map((item) => [`${item.kind}:${item.tag}`, item])).values()]
    .sort((left, right) => right.confidence - left.confidence);
}

/* 画面と保存済みのタグに出す種類。古い保存データに残る推測の種類（気分など）は、あっても出さない。 */
const SHOWN_TAG_KINDS: ReadonlySet<MusicTagKind> = new Set(["genre", "era", "language"]);
export function isShownMusicTagKind(kind: string): boolean {
  return SHOWN_TAG_KINDS.has(kind as MusicTagKind);
}

export function effectiveMusicTags(work: TaggableMusic & { tagSignals?: MusicTagSignal[] }): string[] {
  const signals = work.tagSignals?.length ? work.tagSignals : inferMusicTagSignals(work);
  return signals.filter((item) => item.confidence >= MUSIC_TAG_MIN_CONFIDENCE && isShownMusicTagKind(item.kind)).map((item) => item.tag);
}

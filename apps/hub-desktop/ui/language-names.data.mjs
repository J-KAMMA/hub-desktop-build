// Search-only data for the language chip (not UI text; kept apart so the UI string extractor skips it).
// Japanese and English names let a user find a language by typing either.
export const ENGLISH_NAMES = Object.freeze({
  ja: 'japanese', en: 'english', ko: 'korean', 'zh-CN': 'chinese simplified', es: 'spanish', 'pt-BR': 'portuguese brazil', fr: 'french',
  de: 'german', id: 'indonesian', hi: 'hindi', ar: 'arabic', ru: 'russian', tr: 'turkish', vi: 'vietnamese', th: 'thai',
});
export const JA_NAMES = Object.freeze({
  ja: '日本語', en: '英語', ko: '韓国語', 'zh-CN': '中国語', es: 'スペイン語', 'pt-BR': 'ポルトガル語', fr: 'フランス語',
  de: 'ドイツ語', id: 'インドネシア語', hi: 'ヒンディー語', ar: 'アラビア語', ru: 'ロシア語', tr: 'トルコ語', vi: 'ベトナム語', th: 'タイ語',
});
export const LANGUAGE_KEYWORDS = '言語 language english 英語 日本語 japanese';

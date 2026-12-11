// P2P マーケット：買い手の「住所をDM」で売り手のプロフィールを決める。
// 出品が持つのは売り手のアクター URL。ハンドルは URL の末尾から作るだけなので、Hub をまたぐと別人と衝突しうる。
// そのため、ハブが返したプロフィールが同じアクター URL の外部アクター（自分と同じ Hub なら内部の人）であるときだけ採る。
// 決められないときは p2p_dm_unresolved を投げ、何も開かない。
const sameUrl = (a, b) => {
  try { const x = new URL(a), y = new URL(b); return x.origin === y.origin && x.pathname.replace(/\/+$/, '') === y.pathname.replace(/\/+$/, '') && x.search === y.search; } catch { return false; }
};

/** @returns {Promise<string>} 売り手のプロフィール ID */
export async function resolveSellerProfileId({ actor, ownActor, invoke }) {
  const fail = () => new Error('p2p_dm_unresolved');
  let target;
  try { target = new URL(actor); } catch { throw fail(); }
  if (target.protocol !== 'https:' && target.protocol !== 'http:') throw fail();
  const name = decodeURIComponent(target.pathname.split('/').filter(Boolean).at(-1) ?? '');
  if (!name) throw fail();
  let own = false;
  try { own = Boolean(ownActor) && new URL(ownActor).origin === target.origin; } catch { own = false; }
  const handle = own ? name : `${name}@${target.host}`;
  let found;
  try { found = await invoke('hub_detail', { name: 'profile', ids: [handle] }); } catch { throw fail(); }
  const profile = found?.profile;
  if (!profile || typeof profile.id !== 'string' || !profile.id) throw fail();
  if (own) { if (found.isRemote) throw fail(); return profile.id; }
  if (found.isRemote !== true || typeof profile.actorUrl !== 'string' || !sameUrl(profile.actorUrl, actor)) throw fail();
  return profile.id;
}

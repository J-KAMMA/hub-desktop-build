// 他のハブの利用者の書き込みのうち、自動で保留されたものを、モデレーター以上が公開か破棄する。
// Web と同じ関数にハブ側で着く。権限はハブが検べ、読めなければ何も出さない。文は出さず、本文はすべて textContent。

const EXCERPT = 160;

function originHost(objectUrl) {
  try { return new URL(String(objectUrl)).host; } catch { return ''; }
}

export function remoteHeldList({ document, invoke, communityId, friendlyError = (error) => String(error?.message ?? error) }) {
  const root = document.createElement('div');
  root.className = 'detail-form remote-held';
  root.hidden = true;
  const list = document.createElement('ul');
  list.className = 'remote-held-list';
  const status = document.createElement('p');
  status.className = 'meta';
  status.setAttribute('role', 'status');
  root.append(list, status);
  let items = [];
  let busy = false;

  const paint = () => {
    root.hidden = items.length === 0 && !status.textContent;
    list.replaceChildren(...items.map((item) => {
      const row = document.createElement('li');
      row.className = 'remote-held-item';
      const who = document.createElement('p');
      who.className = 'meta';
      who.textContent = [item.authorHandle ? `@${item.authorHandle}` : '', originHost(item.objectUrl)].filter(Boolean).join(' ・ ');
      const text = document.createElement('p');
      const body = String(item.body ?? '');
      text.textContent = body.length > EXCERPT ? `${body.slice(0, EXCERPT)}…` : body;
      const release = document.createElement('button');
      release.type = 'button';
      release.className = 'head-action';
      release.textContent = '公開';
      release.onclick = () => decide(item, 'release');
      const discard = document.createElement('button');
      discard.type = 'button';
      discard.className = 'head-action';
      discard.textContent = '破棄';
      discard.onclick = () => decide(item, 'discard');
      row.append(who, text, release, discard);
      return row;
    }));
  };

  async function refresh() {
    try {
      const next = await invoke('hub_detail', { name: 'community_remote_held', ids: [communityId] });
      items = Array.isArray(next?.held) ? next.held.filter((item) => item && typeof item.objectUrl === 'string') : [];
    } catch {
      items = []; // 権限が無い・読めない: 何も出さない（失敗側に倒す）。
    }
    status.textContent = '';
    paint();
  }

  async function decide(item, decision) {
    if (busy) return;
    busy = true;
    root.querySelectorAll('button').forEach((button) => { button.disabled = true; });
    try {
      await invoke('hub_client_action', { action: 'community_remote_held_decide', target: communityId, options: { objectUrl: item.objectUrl, decision } });
      items = items.filter((entry) => entry.objectUrl !== item.objectUrl);
      status.textContent = '';
    } catch (error) {
      status.textContent = friendlyError(error);
    } finally {
      busy = false;
      paint();
    }
  }

  return { root, list, status, refresh };
}

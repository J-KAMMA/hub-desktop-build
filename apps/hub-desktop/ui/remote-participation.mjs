// コミュニティの持ち主・モデレーターが「他のハブからの参加」をオン/オフする（既定はオフ）。
// Web の community-remote-participation.tsx と同じ関数にハブ側で着く。権限はハブが検べ、足りなければ何も出さない。
// 文は最小限（記号＋短い言葉）。

export function remoteParticipationControl({ document, invoke, icon = () => '', communityId, confirmEnable = () => true, friendlyError = (error) => String(error?.message ?? error) }) {
  const root = document.createElement('div');
  root.className = 'detail-form remote-participation';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'head-action';
  const status = document.createElement('p');
  status.className = 'meta';
  status.setAttribute('role', 'status');
  root.append(button, status);
  root.hidden = true;
  let state = null;
  let busy = false;

  const paint = () => {
    root.hidden = !state;
    if (!state) return;
    button.setAttribute('aria-pressed', String(state.enabled));
    const mark = document.createElement('span');
    mark.className = 'remote-communities-icon';
    mark.setAttribute('aria-hidden', 'true');
    mark.innerHTML = icon('globe');
    const text = document.createElement('span');
    text.textContent = `他のハブからの参加 ${state.enabled ? 'オン' : 'オフ'}`;
    button.replaceChildren(mark, text);
    const counts = state.enabled ? [`参加中 ${state.members?.active ?? 0}`, `承認待ち ${state.members?.pending ?? 0}`, state.held ? `保留 ${state.held}` : ''] : [];
    status.textContent = counts.filter(Boolean).join(' ・ ');
  };

  async function refresh() {
    try {
      const next = await invoke('hub_detail', { name: 'community_remote_participation', ids: [communityId] });
      state = next && typeof next.enabled === 'boolean' ? next : null;
    } catch {
      state = null; // 権限が無い・読めない: 何も出さない（失敗側に倒す）。
    }
    paint();
  }

  button.onclick = async () => {
    if (!state || busy) return;
    const enabled = !state.enabled;
    if (enabled && !confirmEnable()) return;
    busy = true;
    button.disabled = true;
    try {
      await invoke('hub_client_action', { action: 'community_remote_participation_set', target: communityId, options: { enabled } });
      await refresh();
    } catch (error) {
      status.textContent = friendlyError(error);
    } finally {
      busy = false;
      button.disabled = false;
    }
  };

  return { root, button, status, refresh };
}

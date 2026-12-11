// 他のハブのコミュニティ（ActivityPub の Group）。Web の remote-communities.tsx と同じ流れを Desktop に置く。
// 通信は hub_client / hub_detail / hub_client_action の閉じた名前だけ（Rust 側 federation_groups.rs が形を絞る）。
// 参加は申し込みで、持ち主のハブが受け入れる（accepted）まで書き込めない。出るのは持ち主のハブが配った発言だけ。
// 文は最小限（記号＋短い言葉）。本文は textContent だけで描く。

const STATE = {
  accepted: { icon: 'check', label: '参加中' },
  pending: { icon: 'clock', label: '承認待ち' },
  rejected: { icon: 'x', label: '断られました' },
  removed: { icon: 'x', label: '外されました' },
  banned: { icon: 'x', label: '参加できません' },
};

export function remoteCommunityStateLabel(state) {
  return STATE[state]?.label ?? '不明';
}

// 入力は「名前@ホスト」（先頭の ! か @ は許す）。Rust 側と同じ形で、最終の検査は Rust とハブが行う。
export function normalizeCommunityAddress(value) {
  if (typeof value !== 'string') return null;
  const text = value.trim().replace(/^[!@]/u, '');
  const at = text.indexOf('@');
  if (at < 1 || at !== text.lastIndexOf('@') || text.length > 320) return null;
  const name = text.slice(0, at);
  const host = text.slice(at + 1);
  if (!/^[A-Za-z0-9_.-]{1,64}$/u.test(name) || !/^[A-Za-z0-9.-]+(?::\d{1,5})?$/u.test(host) || !host.includes('.') || /^[.-]/u.test(host)) return null;
  return text;
}

export function remoteCommunitiesPanel({ document, invoke, icon = () => '', friendlyError = (error) => String(error?.message ?? error) }) {
  const el = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };
  const withIcon = (node, name, text) => {
    const mark = el('span', 'remote-communities-icon');
    mark.setAttribute('aria-hidden', 'true');
    mark.innerHTML = icon(name);
    node.replaceChildren(mark, el('span', '', text));
  };

  const root = el('section', 'detail-form remote-communities');
  const head = el('p', 'meta');
  withIcon(head, 'globe', '他のハブのコミュニティ');
  const row = el('div', 'detail-form-row');
  const input = el('input');
  input.type = 'text';
  input.placeholder = 'name@hub.example';
  input.maxLength = 320;
  input.setAttribute('aria-label', '他のハブのコミュニティ（名前@ホスト）');
  const joinButton = el('button', 'head-action');
  joinButton.type = 'button';
  withIcon(joinButton, 'people', '参加');
  row.append(input, joinButton);
  const status = el('p', 'meta');
  status.setAttribute('role', 'status');
  const list = el('ul', 'remote-communities-list');
  const view = el('div', 'remote-communities-view');
  root.append(head, row, status, list, view);

  let selected = null;
  let busy = false;

  async function guarded(task) {
    if (busy) return;
    busy = true;
    status.textContent = '';
    try { await task(); } catch (error) { status.textContent = friendlyError(error); } finally { busy = false; }
  }

  async function refresh() {
    let communities = [];
    try {
      const result = await invoke('hub_client', { name: 'remote_communities' });
      communities = Array.isArray(result?.communities) ? result.communities.slice(0, 100) : [];
    } catch { /* 一覧は補助。参加の操作自体は動く。 */ }
    list.replaceChildren(...communities.map((community) => {
      const li = el('li');
      const open = el('button', 'head-action');
      open.type = 'button';
      open.dataset.communityId = String(community.id);
      open.setAttribute('aria-pressed', String(selected === community.id));
      const state = STATE[community.state] ?? { icon: 'info', label: '不明' };
      withIcon(open, state.icon, `${String(community.name)} ${String(community.address)} ${state.label}`);
      open.onclick = () => { selected = community.id; void guarded(() => show(community.id)); };
      li.append(open);
      return li;
    }));
  }

  async function show(id) {
    const data = await invoke('hub_detail', { name: 'remote_community', ids: [id] });
    if (selected !== id) return;
    renderView(data);
  }

  function renderView(data) {
    const community = data?.community;
    if (!community) { view.replaceChildren(); return; }
    const items = Array.isArray(data.items) ? data.items : [];
    const accepted = community.state === 'accepted';
    const title = el('p', 'meta');
    const state = STATE[community.state] ?? { icon: 'info', label: '不明' };
    withIcon(title, state.icon, `${String(community.name)} @${String(community.host)} ${state.label}`);
    const leave = el('button', 'head-action');
    leave.type = 'button';
    withIcon(leave, 'x', accepted ? '退出' : '取り消す');
    leave.onclick = () => void guarded(async () => {
      await invoke('hub_client_action', { action: 'leave_remote_community', target: community.id });
      selected = null;
      view.replaceChildren();
      await refresh();
    });
    const parts = [title];
    let replyTo = null;
    if (accepted) {
      const form = el('div', 'detail-form');
      const titleInput = el('input');
      titleInput.type = 'text';
      titleInput.maxLength = 100;
      titleInput.setAttribute('aria-label', '題名');
      titleInput.placeholder = '題名';
      const body = el('textarea');
      body.maxLength = 1900;
      body.rows = 3;
      body.setAttribute('aria-label', '本文');
      const replyNote = el('p', 'meta');
      replyNote.hidden = true;
      const send = el('button', 'head-action');
      send.type = 'button';
      withIcon(send, 'compose', '送る');
      send.onclick = () => void guarded(async () => {
        const text = body.value.trim();
        const heading = replyTo ? '' : titleInput.value.trim();
        if (!text && !heading) return;
        await invoke('hub_client_action', {
          action: 'remote_community_post', target: community.id, text,
          options: { title: heading, replyToItemId: replyTo?.id ?? null },
        });
        body.value = '';
        titleInput.value = '';
        replyTo = null;
        replyNote.hidden = true;
        titleInput.hidden = false;
        status.textContent = '送信済み（持ち主のハブの確認待ち）';
        await show(community.id);
      });
      view.setReply = (item) => {
        replyTo = item;
        titleInput.hidden = true;
        replyNote.hidden = false;
        withIcon(replyNote, 'reply', String(item.authorName ?? ''));
        body.focus?.();
      };
      form.append(titleInput, replyNote, body, send);
      parts.push(form);
    }
    parts.push(leave);
    if (accepted) {
      if (!items.length) parts.push(el('p', 'meta', '—'));
      for (const item of items) {
        const card = el('article', 'remote-communities-item');
        if (item.inReplyToItemId) card.dataset.reply = 'true';
        if (item.title) card.append(el('strong', '', String(item.title)));
        card.append(el('p', '', String(item.body ?? '')));
        const by = el('p', 'meta', `${String(item.authorName ?? '')} @${String(item.authorHandle ?? '')}${item.hostAuthored ? ' ・主催' : ''}`);
        const actions = el('div', 'detail-form-row');
        const reply = el('button', 'head-action');
        reply.type = 'button';
        withIcon(reply, 'reply', '返信');
        reply.onclick = () => view.setReply?.(item);
        actions.append(reply);
        if (item.own) {
          const withdraw = el('button', 'head-action');
          withdraw.type = 'button';
          withIcon(withdraw, 'x', '取り下げ');
          withdraw.onclick = () => void guarded(async () => {
            await invoke('hub_client_action', { action: 'remote_community_post_delete', target: community.id, options: { itemId: item.id } });
            await show(community.id);
          });
          actions.append(withdraw);
        }
        card.append(by, actions);
        parts.push(card);
      }
    }
    view.replaceChildren(...parts);
  }

  joinButton.onclick = () => {
    const handle = normalizeCommunityAddress(input.value);
    if (!handle) { status.textContent = 'name@host'; return; }
    void guarded(async () => {
      joinButton.disabled = true;
      try {
        const joined = await invoke('hub_client_action', { action: 'join_remote_community', options: { handle } });
        input.value = '';
        status.textContent = joined?.state === 'accepted' ? '参加しました' : '申し込みました';
        selected = typeof joined?.remoteCommunityId === 'string' ? joined.remoteCommunityId : null;
        await refresh();
        if (selected) await show(selected);
      } finally { joinButton.disabled = false; }
    });
  };

  return { root, input, joinButton, status, list, view, refresh };
}

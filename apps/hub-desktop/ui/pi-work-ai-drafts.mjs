// AI が作った下書き（投稿・記事）を、作業の画面にカードで出す。公開はしない：押すと既存の作成欄に書き込むだけ。
// 来る形：window の pi-work:draft {runId, draft:{id,kind,title,body,language,createdAtMs}} と、作業記録の drafts[]。
const control = /[\u0000-\u001f\u007f-\u009f]/g;
const KINDS = new Map([['post', '投稿'], ['article', '記事']]);

export function normalizeDraft(raw) {
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const id = typeof raw.id === 'string' ? raw.id.trim() : '';
  const kind = typeof raw.kind === 'string' ? raw.kind : '';
  const body = typeof raw.body === 'string' ? raw.body.replace(/\r\n/g, '\n') : '';
  const title = typeof raw.title === 'string' ? raw.title.replace(control, ' ').replace(/\s+/g, ' ').trim() : '';
  if (!id || id.length > 64 || !KINDS.has(kind) || !body.trim() || body.length > 200000 || title.length > 240) return null;
  const language = typeof raw.language === 'string' && /^[A-Za-z-]{2,16}$/.test(raw.language) ? raw.language : '';
  const createdAtMs = Number.isSafeInteger(raw.createdAtMs) && raw.createdAtMs >= 0 ? raw.createdAtMs : 0;
  return { id, kind, title, body, language, createdAtMs };
}

export function createAiDraftStore() {
  const byRun = new Map();
  let version = 0;
  return {
    get version() { return version; },
    add(detail) {
      const runId = typeof detail?.runId === 'string' ? detail.runId : '';
      const draft = normalizeDraft(detail?.draft);
      if (!runId || !draft) return false;
      const list = byRun.get(runId) ?? [];
      if (list.some((item) => item.id === draft.id)) return false;
      byRun.set(runId, [...list, draft].slice(-20)); version += 1;
      while (byRun.size > 20) byRun.delete(byRun.keys().next().value);
      return true;
    },
    /// 作業記録の drafts と、イベントで届いた分を合わせる（id で重複を除く）。
    of(run) {
      const seen = new Set(), out = [];
      for (const raw of [...(Array.isArray(run?.drafts) ? run.drafts : []), ...(byRun.get(run?.id) ?? [])]) {
        const draft = normalizeDraft(raw);
        if (draft && !seen.has(draft.id)) { seen.add(draft.id); out.push(draft); }
      }
      return out;
    }
  };
}

const ICON = { post: 'M5 5h14v10H10l-5 4Z', article: 'M7 3h7l4 4v14H7zM14 3v4h4M10 12h5M10 16h5' };
export function renderDraftCards({ document, drafts, onOpen }) {
  const root = document.createElement('section'); root.className = 'piw-drafts'; root.setAttribute('aria-label', '下書き');
  for (const draft of drafts) {
    const card = document.createElement('div'); card.className = 'piw-draft'; card.dataset.kind = draft.kind;
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('class', 'piw-draft-icon'); svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path'); path.setAttribute('d', ICON[draft.kind]); svg.append(path);
    const title = document.createElement('span'); title.className = 'piw-draft-title';
    const first = draft.title || draft.body.trim().split('\n')[0].slice(0, 60);
    title.textContent = first; title.title = `${KINDS.get(draft.kind)}の下書き · ${first}`;
    const open = document.createElement('button'); open.type = 'button'; open.className = 'piw-changes-open piw-draft-open'; open.textContent = '下書きを開く';
    open.addEventListener('click', () => onOpen?.(draft));
    card.append(svg, title, open); root.append(card);
  }
  return root;
}

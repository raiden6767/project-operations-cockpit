'use strict';

/* ------------------------------------------------------------------ state */

const state = {
  projectTab: 'overview',
  currentProject: null,
  dashboard: null,
  authStatus: null,
  authOperator: null,
  currentOperator: null,
  terminals: null,
  terminal: null,
  deviceTimer: null,
  searchItems: [],
  githubConnections: [],
  activeGithubIdentity: null,
};

const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));

/* ---------------------------------------------------------------- helpers */

function escapeHtml(value) {
  return String(value ?? '').replace(/[&<>"']/g, (ch) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  })[ch]);
}

function humanize(value) {
  return String(value ?? '')
    .replace(/[_-]+/g, ' ')
    .replace(/\b\w/g, (c) => c.toUpperCase());
}

function operatorLabel(operatorId) {
  const operator = state.authStatus?.operators?.find((item) => item.operator_id === operatorId);
  return operator?.display_name || (operatorId ? humanize(operatorId) : 'unassigned');
}

function operatorOptions(selected) {
  const operators = state.authStatus?.operators || [];
  return `<option value="">unassigned</option>${operators.map((operator) => `<option value="${escapeHtml(operator.operator_id)}" ${operator.operator_id === selected ? 'selected' : ''}>${escapeHtml(operator.display_name)}</option>`).join('')}`;
}

function fmtDate(value) {
  if (!value) return '–';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '–';
  return date.toLocaleString(undefined, {
    month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit',
  });
}

function relTime(value) {
  if (!value) return 'never';
  const then = new Date(value).getTime();
  if (Number.isNaN(then)) return 'never';
  const seconds = Math.round((Date.now() - then) / 1000);
  if (seconds < 60) return 'just now';
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.round(hours / 24);
  if (days < 30) return `${days}d ago`;
  return fmtDate(value);
}

function splitList(value) {
  return String(value || '')
    .split(',')
    .map((part) => part.trim())
    .filter(Boolean);
}

function chipClass(status) {
  const s = String(status || '').toLowerCase();
  if (['verified', 'submitted', 'resolved', 'done', 'connected', 'healthy', 'ok', 'pass', 'success', 'passed'].includes(s)) return 'good';
  if (['in_review', 'ready_for_verification', 'acknowledged', 'in_progress', 'open', 'pending', 'setup', 'not_started', 'reopened', 'queued'].includes(s)) return 'warn';
  if (['blocked', 'failed', 'critical', 'error', 'revoked', 'expired', 'rejected', 'conflict', 'failure'].includes(s)) return 'bad';
  if (['merged', 'linked_to_pr', 'in_development', 'info'].includes(s)) return 'info';
  return 'neutral';
}

function chip(status) {
  if (!status) return '<span class="chip neutral no-dot">none</span>';
  return `<span class="chip ${chipClass(status)}">${escapeHtml(humanize(status))}</span>`;
}

function severityClass(severity) {
  switch (String(severity || '').toLowerCase()) {
    case 'critical': return 'bad';
    case 'high': return 'warn';
    case 'medium': return 'info';
    default: return 'neutral';
  }
}

function emptyState(title, detail = '') {
  return `<div class="empty"><strong>${escapeHtml(title)}</strong>${escapeHtml(detail)}</div>`;
}

function errorState(error) {
  return `<div class="empty"><strong>Something went wrong</strong>${escapeHtml(error.message || error)}</div>`;
}

/* -------------------------------------------------------------------- api */

async function api(path, options = {}) {
  const headers = { ...(options.headers || {}) };
  if (options.body !== undefined && !headers['content-type']) headers['content-type'] = 'application/json';
  const response = await fetch(`/api${path}`, { ...options, headers });
  if (response.status === 401) {
    showAuthScreen().catch(() => {});
    throw new Error('Sign in required');
  }
  if (!response.ok) {
    let message = `${response.status} ${response.statusText}`;
    try {
      const data = await response.json();
      if (data && data.error) message = data.error;
    } catch { /* non-JSON error body */ }
    throw new Error(message);
  }
  return response.status === 204 ? null : response.json();
}

/* ---------------------------------------------------------------- feedback */

function toast(message, kind = '') {
  const element = document.createElement('div');
  element.className = `toast ${kind}`;
  element.textContent = message;
  $('#toast-root').append(element);
  setTimeout(() => element.remove(), 4500);
}

function openModal(title, bodyHtml) {
  $('#modal-root').innerHTML = `
    <div class="modal-backdrop">
      <div class="modal" role="dialog" aria-modal="true" aria-label="${escapeHtml(title)}">
        <header>
          <h2>${escapeHtml(title)}</h2>
          <button class="modal-close" data-action="close-modal" aria-label="Close">×</button>
        </header>
        <div class="modal-body">${bodyHtml}</div>
      </div>
    </div>`;
}

function closeModal() {
  $('#modal-root').innerHTML = '';
}

function stopDevicePolling() {
  if (state.deviceTimer) {
    clearTimeout(state.deviceTimer);
    state.deviceTimer = null;
  }
}

function startDevicePolling(credentialRef, info) {
  stopDevicePolling();
  openModal('Authorize GitHub', `
    <div class="stack">
      <p>Enter this code on GitHub to authorize this machine:</p>
      <p class="mono" style="font-size:22px;letter-spacing:.12em;margin:0">${escapeHtml(info.user_code)}</p>
      <p><a href="${escapeHtml(info.verification_uri)}" target="_blank" rel="noreferrer">${escapeHtml(info.verification_uri)}</a></p>
      <p class="muted small" id="device-status">Waiting for authorization…</p>
      <p class="hint-text">The token is stored in the OS credential store. It is never shown in the cockpit or written to the database.</p>
      <div class="form-actions"><button class="btn" data-action="close-modal">Cancel</button></div>
    </div>`);
  let interval = Math.max(5, info.interval || 5) * 1000;
  const tick = async () => {
    try {
      const result = await api('/github/device/poll', {
        method: 'POST',
        body: JSON.stringify({ credential_ref: credentialRef }),
      });
      if (result.status === 'authorized') {
        stopDevicePolling();
        closeModal();
        toast(`GitHub connected (scopes: ${result.scopes || 'none'})`, 'success');
        render();
        return;
      }
      if (result.status === 'slow_down' && result.interval) interval = result.interval * 1000;
      const statusElement = $('#device-status');
      if (statusElement) {
        statusElement.textContent = result.status === 'pending'
          ? 'Waiting for authorization…'
          : 'GitHub asked us to slow down; still waiting…';
      }
    } catch (error) {
      stopDevicePolling();
      const statusElement = $('#device-status');
      if (statusElement) statusElement.textContent = error.message;
      return;
    }
    state.deviceTimer = setTimeout(tick, interval);
  };
  state.deviceTimer = setTimeout(tick, interval);
}

/* ------------------------------------------------------------------- auth */

async function fetchAuthStatus() {
  const response = await fetch('/api/auth/status');
  if (!response.ok) throw new Error('Could not load sign-in status');
  return response.json();
}

function updateSessionFooter(status) {
  const name = $('#session-name');
  const avatar = $('#session-avatar');
  const logout = document.querySelector('[data-action="logout"]');
  if (!name) return;
  if (status && status.authenticated && status.operator) {
    name.textContent = `Signed in as ${status.operator.display_name}`;
    if (avatar) {
      avatar.textContent = (status.operator.display_name || status.operator.id || '?')
        .split(/\s+/)
        .map((part) => part[0])
        .join('')
        .slice(0, 2)
        .toUpperCase();
    }
    if (logout) logout.classList.remove('hidden');
  } else {
    name.textContent = 'Not signed in';
    if (avatar) avatar.textContent = '–';
    if (logout) logout.classList.add('hidden');
  }
}

async function loadGithubConnections() {
  try {
    const connections = await api('/github/connections');
    state.githubConnections = connections;
    state.activeGithubIdentity = (connections.find((connection) => connection.active) || {}).id || null;
  } catch (error) {
    state.githubConnections = [];
    state.activeGithubIdentity = null;
  }
  renderIdentitySwitcher();
}

function identityCommands() {
  return (state.githubConnections || [])
    .filter((connection) => connection.connected)
    .map((connection) => ({
      id: `switch-identity:${connection.id}`,
      title: `Switch GitHub identity: ${connection.login}`,
      hint: connection.active ? 'Identity (active)' : 'Identity',
    }));
}

function renderIdentitySwitcher() {
  const container = $('#identity-switcher');
  if (!container) return;
  const connected = (state.githubConnections || []).filter((connection) => connection.connected);
  if (!connected.length) {
    container.innerHTML = '';
    return;
  }
  const active = connected.find((connection) => connection.active) || connected[0];
  container.innerHTML = `<span class="gh-label">GH</span>
    <select id="github-identity-select" title="Active GitHub identity">
      ${connected.map((connection) => `<option value="${escapeHtml(connection.id)}" ${connection.id === active.id ? 'selected' : ''}>${escapeHtml(connection.login)}${connection.operator_id ? ` · ${escapeHtml(connection.operator_id)}` : ''}</option>`).join('')}
    </select>`;
}

async function refreshNotificationBadge() {
  try {
    const { unread } = await api('/notifications/unread-count');
    const badge = $('#notification-count');
    if (badge) {
      badge.textContent = unread > 99 ? '99+' : String(unread);
      badge.classList.toggle('hidden', !unread);
    }
  } catch (error) {
    // Signed out or temporarily unavailable; the badge simply stays hidden.
  }
}

async function openNotifications() {
  const notifications = await api('/notifications');
  openModal('Notifications', `
    <div class="stack">
      <div class="row" style="justify-content:flex-end"><button class="btn small" data-action="read-all-notifications">Mark all read</button></div>
      ${notifications.length ? notifications.map((notification) => `
        <div class="list-row">
          <div class="lr-main">
            <div class="lr-title">${escapeHtml(notification.title)} ${notification.read_at ? '' : '<span class="chip warn">new</span>'}</div>
            <div class="lr-sub">${escapeHtml(notification.body)} · ${relTime(notification.created_at)}</div>
          </div>
          ${notification.read_at ? '' : `<button class="btn small" data-action="read-notification" data-id="${escapeHtml(notification.id)}">Mark read</button>`}
        </div>`).join('') : emptyState('No notifications')}
    </div>`);
}

function renderAuthScreen(status) {
  state.authStatus = status;
  const operators = status.operators || [];
  if (!state.authOperator || !operators.some((operator) => operator.operator_id === state.authOperator)) {
    state.authOperator = operators.length ? operators[0].operator_id : null;
  }
  const selected = operators.find((operator) => operator.operator_id === state.authOperator);
  const passwordSet = Boolean(selected && selected.password_set);
  updateSessionFooter(status);
  $('#view').innerHTML = `
    <div class="auth-wrap">
      <section class="card auth-card">
        <div class="brand">
          <div class="brand-mark" aria-hidden="true">R</div>
          <div class="brand-text"><strong>Rivet</strong><span>Project operations</span></div>
        </div>
        <h1>${passwordSet ? 'Sign in' : 'Set up your account'}</h1>
        <p class="muted small">Individual operator accounts. Sessions are local to this machine.</p>
        <label style="margin:16px 0 12px">Operator
          <select id="auth-operator">
            ${operators.map((operator) => `<option value="${escapeHtml(operator.operator_id)}" ${operator.operator_id === state.authOperator ? 'selected' : ''}>${escapeHtml(operator.display_name)}${operator.password_set ? '' : ' (setup needed)'}</option>`).join('')}
          </select>
        </label>
        ${passwordSet ? `
          <form data-form="auth-login" class="stack">
            <input type="hidden" name="operator_id" value="${escapeHtml(state.authOperator)}">
            <label>Password <input type="password" name="password" autocomplete="current-password" required></label>
            <div class="form-actions"><button class="btn primary" type="submit">Sign in</button></div>
          </form>` : `
          <form data-form="auth-setup" class="stack">
            <input type="hidden" name="operator_id" value="${escapeHtml(state.authOperator)}">
            <label>Your name <input name="display_name" value="${escapeHtml(selected.display_name || '')}" maxlength="80" required></label>
            <label>New password <input type="password" name="password" autocomplete="new-password" minlength="10" required></label>
            <label>Confirm password <input type="password" name="confirm_password" autocomplete="new-password" minlength="10" required></label>
            <p class="hint-text">At least 10 characters. There is no remote password recovery: this local database is the account store.</p>
            <div class="form-actions"><button class="btn primary" type="submit">Set password &amp; sign in</button></div>
          </form>`}
      </section>
    </div>`;
}

async function showAuthScreen(status) {
  const resolved = status || (await fetchAuthStatus());
  state.authStatus = resolved;
  document.body.classList.add('auth-mode');
  const switcher = $('#identity-switcher');
  if (switcher) switcher.innerHTML = '';
  renderAuthScreen(resolved);
  $('#freshness').textContent = 'signed out';
}

async function boot() {
  try {
    const status = await fetchAuthStatus();
    state.authStatus = status;
    if (status.authenticated) {
      document.body.classList.remove('auth-mode');
      state.currentOperator = status.operator;
      updateSessionFooter(status);
      await loadGithubConnections();
      await refreshNotificationBadge();
      render();
    } else {
      await showAuthScreen(status);
    }
  } catch (error) {
    $('#view').innerHTML = errorState(error);
  }
}

/* ----------------------------------------------------------------- router */

function parseRoute() {
  const raw = location.hash.replace(/^#\/?/, '') || 'operations';
  const [section, ...rest] = raw.split('/');
  return { section, id: rest.join('/') || null };
}

let renderInFlight = 0;

async function render() {
  const route = parseRoute();
  $$('#nav a').forEach((link) => link.classList.toggle('active', link.dataset.route === route.section));
  const view = $('#view');
  const token = ++renderInFlight;
  view.innerHTML = '<div class="empty">Loading…</div>';
  try {
    switch (route.section) {
      case 'operations': await renderOperations(view); break;
      case 'students': await renderStudents(view); break;
      case 'projects': await renderProjects(view); break;
      case 'project': await renderProject(view, route.id); break;
      case 'attention': await renderAttention(view); break;
      case 'activity': await renderActivity(view); break;
      case 'workspaces': await renderWorkspaces(view); break;
      case 'automations': await renderAutomations(view); break;
      case 'settings': await renderSettings(view); break;
      default:
        view.innerHTML = `<div class="empty"><strong>Page not found</strong>The route “${escapeHtml(route.section)}” does not exist.</div>`;
    }
    if (token === renderInFlight) {
      $('#freshness').textContent = `Updated ${new Date().toLocaleTimeString()}`;
    }
  } catch (error) {
    if (token === renderInFlight) view.innerHTML = errorState(error);
  }
}

window.addEventListener('hashchange', () => {
  state.projectTab = 'overview';
  stopDevicePolling();
  render();
});

/* --------------------------------------------------------------- fragments */

function statCard(label, value, hint, extraClass = '', _badge = '', suffix = '') {
  return `
    <div class="stat ${extraClass}">
      <div class="label">${escapeHtml(label)}</div>
      <div class="value">${escapeHtml(value)}${suffix ? `<span class="suffix">${escapeHtml(suffix)}</span>` : ''}</div>
      <div class="hint">${escapeHtml(hint)}</div>
    </div>`;
}

function barRow(label, count, max) {
  const width = max > 0 ? Math.round((count / max) * 100) : 0;
  return `
    <div class="bar-row">
      <span class="bar-label">${escapeHtml(humanize(label))}</span>
      <div class="bar-track"><div class="bar-fill" style="width:${width}%"></div></div>
      <span class="bar-value">${count}</span>
    </div>`;
}

function timeline(events) {
  if (!events || !events.length) return emptyState('No activity yet', 'Operator actions appear here as they happen.');
  return `<div class="timeline">${events.map((event) => {
    const device = event.payload?.device_id || event.device_id;
    return `
    <div class="timeline-item">
      <div class="timeline-dot"></div>
      <div class="tl-main">
        <div class="tl-summary">${escapeHtml(event.summary)}</div>
        <div class="tl-meta">${escapeHtml(event.actor?.display_name || event.actor_id || 'unknown actor')} · ${escapeHtml(humanize(event.actor?.actor_type || ''))} · ${relTime(event.created_at)}${event.project_id ? ` · <span class="mono">${escapeHtml(event.project_id)}</span>` : ''}${device ? ` · <span class="chip neutral no-dot" title="Originating device">${escapeHtml(device)}</span>` : ''}</div>
      </div>
    </div>`;
  }).join('')}</div>`;
}

function attentionTable(items) {
  if (!items || !items.length) return emptyState('Queue is clear', 'Nothing currently needs operator attention.');
  return `
    <div class="table-wrap">
      <table>
        <thead><tr><th>Item</th><th>Project</th><th>Severity</th><th>Status</th><th>Assigned</th></tr></thead>
        <tbody>
          ${items.map((item) => `
            <tr>
              <td><a href="#/attention">${escapeHtml(item.title)}</a><span class="sub mono">${escapeHtml(item.source)}</span></td>
              <td class="mono">${escapeHtml(item.project_id)}</td>
              <td><span class="chip ${severityClass(item.severity)}">${escapeHtml(humanize(item.severity))}</span></td>
              <td>${chip(item.status)}</td>
              <td>${escapeHtml(item.assigned_to ? operatorLabel(item.assigned_to) : '–')}</td>
            </tr>`).join('')}
        </tbody>
      </table>
    </div>`;
}

function milestoneList(milestones) {
  if (!milestones || !milestones.length) return emptyState('No upcoming milestones');
  return `<div class="list">${milestones.map((milestone) => {
    const overdue = milestone.due_at && new Date(milestone.due_at).getTime() < Date.now();
    return `
      <div class="list-row">
        <div class="lr-main">
          <div class="lr-title">${escapeHtml(milestone.title)}</div>
          <div class="lr-sub mono">${escapeHtml(milestone.project_id)}</div>
        </div>
        <span class="chip ${overdue ? 'bad' : 'warn'}">${overdue ? 'overdue' : fmtDate(milestone.due_at)}</span>
      </div>`;
  }).join('')}</div>`;
}

function checksTable(runs) {
  if (!runs || !runs.length) return emptyState('No checks have run', 'Run checks to record deterministic results.');
  return `
    <div class="table-wrap"><table>
      <thead><tr><th>Check</th><th>Result</th><th>Evidence</th><th>Last run</th></tr></thead>
      <tbody>${runs.map((run) => `
        <tr>
          <td class="mono">${escapeHtml(run.check_id)}</td>
          <td>${chip(run.result)}</td>
          <td class="muted">${escapeHtml(run.evidence || run.error || '–')}</td>
          <td class="faint">${relTime(run.started_at)}</td>
        </tr>`).join('')}
      </tbody>
    </table></div>`;
}

function healthRow(label, count, kind, detail) {
  return `
    <div class="list-row">
      <div class="lr-main">
        <div class="lr-title">${escapeHtml(label)}</div>
        <div class="lr-sub">${escapeHtml(detail)}</div>
      </div>
      <span class="chip ${kind}">${count}</span>
    </div>`;
}

function statusSelect(selected) {
  const statuses = ['not_started', 'setup', 'in_development', 'in_review', 'blocked', 'ready_for_verification', 'verified', 'submitted', 'archived'];
  return statuses.map((status) => `<option value="${status}" ${status === selected ? 'selected' : ''}>${humanize(status)}</option>`).join('');
}

function requirementStatusSelect(selected, requirementId) {
  const statuses = ['not_started', 'in_development', 'linked_to_pr', 'merged', 'ready_for_verification', 'verified', 'reopened', 'deferred', 'rejected'];
  return `<select data-role="next-status" data-req="${escapeHtml(requirementId)}">${statuses.map((status) => `<option value="${status}" ${status === selected ? 'selected' : ''}>${humanize(status)}</option>`).join('')}</select>`;
}

/* ------------------------------------------------------------- operations */

async function renderOperations(view) {
  const data = await api('/dashboard');
  state.dashboard = data;
  const counts = Object.fromEntries(data.project_status_counts || []);
  const max = Math.max(1, ...Object.values(counts));
  const active = (counts.in_development || 0) + (counts.in_review || 0) + (counts.ready_for_verification || 0) + (counts.blocked || 0);
  const requirementCounts = Object.fromEntries(data.requirement_status_counts || []);
  const awaitingVerification = (requirementCounts.ready_for_verification || 0) + (requirementCounts.merged || 0);
  const navCount = $('#nav-attention-count');
  if (navCount) navCount.textContent = data.open_actions ? String(data.open_actions) : '';

  view.innerHTML = `
    <div class="page-head">
      <div>
        <h1>Operations</h1>
        <p>Everything that needs a human, in one place. Data shown as of this refresh.</p>
      </div>
      <div class="head-actions">
        <a class="btn" href="/api/reports/deadlines.csv" target="_blank" rel="noreferrer">Deadlines CSV</a>
        <a class="btn" href="#/activity">Activity log</a>
        <a class="btn primary" href="#/projects">Open projects</a>
      </div>
    </div>

    <div class="stat-grid">
      ${statCard('Projects', data.projects, `${active} active`, '', 'PRJ')}
      ${statCard('Students', data.students, 'internal references', '', 'STU')}
      ${statCard('Attention queue', data.open_actions, 'open items', data.open_actions ? 'alert' : '', 'ACT')}
      ${statCard('Failing checks', data.check_failures || 0, 'latest check results', data.check_failures ? 'alert' : '', 'CHK')}
      ${statCard('Awaiting verification', awaitingVerification, 'requirements', awaitingVerification ? 'accent' : '', 'VER')}
      ${statCard('Pending events', data.sync.pending_events, data.sync.last_sync_at ? `last sync ${relTime(data.sync.last_sync_at)}` : 'never synced', '', 'SYN')}
    </div>

    <div class="two-col">
      <div class="stack">
        <section class="card flush">
          <div class="card-head"><h2>Attention queue</h2><a class="btn small ghost" href="#/attention">View all</a></div>
          ${attentionTable(data.attention)}
        </section>
        <section class="card flush">
          <div class="card-head"><h2>Recent operator activity</h2><a class="btn small ghost" href="#/activity">View all</a></div>
          <div class="card-body">${timeline(data.recent_activity)}</div>
        </section>
      </div>

      <div class="stack">
        <section class="card">
          <h2 class="section-title">Project pipeline</h2>
          ${['not_started', 'setup', 'in_development', 'in_review', 'blocked', 'ready_for_verification', 'verified', 'submitted', 'archived'].map((status) => barRow(status, counts[status] || 0, max)).join('')}
        </section>
        <section class="card">
          <h2 class="section-title">Upcoming milestones</h2>
          ${milestoneList(data.upcoming_milestones)}
        </section>
        <section class="card">
          <h2 class="section-title">Integration health</h2>
          <div class="list">
            ${healthRow('GitHub identities', data.integrations.github_identities, data.integrations.github_connected ? 'good' : 'warn', data.integrations.github_connected ? 'configured' : 'not connected')}
            ${healthRow('Synchronization', data.sync.open_conflicts, data.sync.open_conflicts ? 'bad' : 'good', data.sync.open_conflicts ? 'conflicts need resolution' : 'no open conflicts')}
            ${healthRow('Backups', data.backup.stale ? '!' : 'OK', data.backup.stale ? 'warn' : 'good', data.backup.last_backup_at ? `last backup ${relTime(data.backup.last_backup_at)}${data.backup.stale ? ' (overdue)' : ''}` : 'no backup recorded yet')}
            ${healthRow('Workspaces', data.workspaces, data.workspaces ? 'good' : 'neutral', 'local workspace records')}
          </div>
        </section>
      </div>
    </div>`;
}

/* --------------------------------------------------------------- students */

async function renderStudents(view) {
  const students = await api('/students');
  // Browser metadata only. Rivet never inspects a WebView2 profile.
  const browsers = await Promise.all(students.map(async (student) => {
    try {
      return await api(`/students/${encodeURIComponent(student.id)}/browser-profile`);
    } catch {
      return null;
    }
  }));
  const activeStudentId = browsers.find((info) => info && info.active)?.student_id || null;
  const browserCell = (student, index) => {
    const info = browsers[index];
    if (!info) return '<span class="faint">unavailable</span>';
    const active = info.active;
    const status = info.profile ? info.profile.status : 'none';
    const blocked = Boolean(activeStudentId && activeStudentId !== student.id);
    return `
      <div class="stack" style="gap:4px">
        <span class="chip ${active ? 'good' : status === 'active' ? 'bad' : 'neutral'} no-dot">${active ? 'active window' : escapeHtml(status)}</span>
        <span class="faint">Rivet sees: unknown · operator: ${escapeHtml(info.operator_confirmed_state || 'unknown')}</span>
        <div class="row" style="gap:4px">
          <button class="btn small" data-action="browser-open" data-id="${escapeHtml(student.id)}" ${active || blocked ? 'disabled' : ''} title="${blocked ? `Close ${escapeHtml(activeStudentId)}'s window first` : 'Open a Rivet-managed GitHub window'}">Open GitHub</button>
          <button class="btn small" data-action="browser-confirm" data-id="${escapeHtml(student.id)}" data-state="signed_in" ${active ? '' : 'disabled'} title="Confirm you saw GitHub signed in">Signed in</button>
          <button class="btn small" data-action="browser-confirm" data-id="${escapeHtml(student.id)}" data-state="signed_out" ${active ? '' : 'disabled'} title="Confirm you saw GitHub signed out">Signed out</button>
          <button class="btn small danger" data-action="browser-reset" data-id="${escapeHtml(student.id)}" ${active ? 'disabled' : ''}>Reset</button>
        </div>
      </div>`;
  };
  view.innerHTML = `
    <div class="page-head">
      <div><h1>Students</h1><p>Internal references, not accounts. Keep personal information minimal.</p></div>
    </div>

    <details class="card create-panel">
      <summary>Add student</summary>
      <div class="create-panel-body">
      <form data-form="create-student" class="form-grid">
        <label>Student ID <input name="id" placeholder="student-024 (auto if empty)"></label>
        <label>Display name <input name="display_name" required></label>
        <label>Alias <input name="alias" placeholder="optional"></label>
        <label>Contact reference <input name="contact_ref" placeholder="only if necessary"></label>
        <label>Contact/consent status <input name="intake_status" placeholder="optional"></label>
        <label style="grid-column:1/-1">Notes <textarea name="notes" rows="2"></textarea></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Create student</button></div>
      </form>
      </div>
    </details>

    <details class="card create-panel">
      <summary>Import student intake CSV</summary>
      <div class="create-panel-body">
      <p class="hint-text">Accepts Google Forms CSV exports. Supported columns include Student Name, Alias, Contact, GitHub Username or Profile URL, Project or Project ID, and Consent/Contact Status. Project selections may use exact names or IDs separated by semicolons. Passwords, tokens, recovery codes, cookies, and authorization codes are rejected.</p>
      <form data-form="import-student-csv" class="form-grid">
        <label>CSV file <input type="file" name="csv_file" accept=".csv,text/csv" required></label>
        <div class="form-actions">
          <button class="btn" type="submit" name="mode" value="preview">Preview (no changes)</button>
          <button class="btn primary" type="submit" name="mode" value="apply">Import students</button>
        </div>
        <p class="hint-text" data-intake-result style="grid-column:1/-1" aria-live="polite"></p>
      </form>
      </div>
    </details>

    <section class="card flush">
      <div class="card-head"><h2>Students (${students.length})</h2></div>
      ${students.length ? `
      <div class="table-wrap">
        <table>
          <thead><tr><th>ID</th><th>Name</th><th>Alias</th><th>Intake status</th><th>Notes</th><th>GitHub browser</th><th>Updated</th></tr></thead>
          <tbody>${students.map((student, index) => `
            <tr>
              <td class="mono">${escapeHtml(student.id)}</td>
              <td>${escapeHtml(student.display_name)}</td>
              <td>${escapeHtml(student.alias || '–')}</td>
              <td>${escapeHtml(student.intake_status || '–')}</td>
              <td class="muted">${escapeHtml(student.notes || '–')}</td>
              <td>${browserCell(student, index)}</td>
              <td class="faint">${relTime(student.updated_at)}</td>
            </tr>`).join('')}
          </tbody>
        </table>
      </div>` : emptyState('No students yet', 'Create the first student record above.')}
    </section>`;
}

/* --------------------------------------------------------------- projects */

async function renderProjects(view) {
  const [projects, students] = await Promise.all([api('/projects'), api('/students')]);
  view.innerHTML = `
    <div class="page-head">
      <div><h1>Projects</h1><p>Each project has a stable internal ID, independent of repository or student names.</p></div>
    </div>

    <details class="card create-panel">
      <summary>Create project</summary>
      <div class="create-panel-body">
      <form data-form="create-project" class="form-grid">
        <label>Name <input name="name" required></label>
        <label>Owner <select name="owner_id">${operatorOptions()}</select></label>
        <label>Reviewer <select name="reviewer_id">${operatorOptions()}</select></label>
        <label>Tech stack <input name="tech_stack" placeholder="Rust, SQLite, Axum"></label>
        <label style="grid-column:1/-1">Students
          <select name="student_ids" multiple size="4">
            ${students.map((student) => `<option value="${escapeHtml(student.id)}">${escapeHtml(student.display_name)} (${escapeHtml(student.id)})</option>`).join('')}
          </select>
        </label>
        <label style="grid-column:1/-1">Description <textarea name="description" rows="2"></textarea></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Create project</button></div>
      </form>
      </div>
    </details>

    <section class="card flush">
      <div class="card-head"><h2>Projects (${projects.length})</h2></div>
      ${projects.length ? `
      <div class="table-wrap">
        <table>
          <thead><tr><th>Project</th><th>Status</th><th>Students</th><th>Owner</th><th>Reviewer</th><th>Updated</th></tr></thead>
          <tbody>${projects.map((project) => `
            <tr>
              <td><a href="#/project/${encodeURIComponent(project.id)}">${escapeHtml(project.name)}</a><span class="sub mono">${escapeHtml(project.id)}</span></td>
              <td>${chip(project.status)}</td>
              <td class="num">${project.student_ids.length}</td>
              <td>${escapeHtml(project.owner_id ? operatorLabel(project.owner_id) : '–')}</td>
              <td>${escapeHtml(project.reviewer_id ? operatorLabel(project.reviewer_id) : '–')}</td>
              <td class="faint">${relTime(project.updated_at)}</td>
            </tr>`).join('')}
          </tbody>
        </table>
      </div>` : emptyState('No projects yet', 'Create a project above, or run “poc seed” for demo data.')}
    </section>`;
}

/* ---------------------------------------------------------- project detail */

function tabLabel(tab) {
  return ({
    pulls: 'Pull requests',
    repository: 'Repository',
    repositories: 'Repo links',
  })[tab] || humanize(tab);
}

function githubIdentityLabel(data) {
  const pinned = data.repositories && data.repositories[0] ? data.repositories[0].identity_ref : null;
  if (pinned) return `${pinned} (pinned)`;
  const active = (state.githubConnections || []).find((connection) => connection.active);
  return active ? `${active.login} (active)` : 'none connected';
}

function githubIdentityStrip() {
  const data = state.currentProject || {};
  const pinned = data.repositories && data.repositories[0] ? data.repositories[0].identity_ref : null;
  const active = (state.githubConnections || []).find((connection) => connection.active);
  return `<div class="context-strip" style="margin-top:0">
    <span>Using identity <strong>${escapeHtml(pinned || (active ? active.login : 'none'))}</strong></span>
    ${pinned ? '<span class="chip info">pinned by repository</span>' : '<span class="chip neutral no-dot">follows active identity</span>'}
  </div>`;
}

async function renderProject(view, id) {
  if (!id) { location.hash = '#/projects'; return; }
  disposeTerminal();
  const data = await api(`/projects/${encodeURIComponent(id)}`);
  state.currentProject = data;
  const project = data.project;
  const tabs = ['overview', 'requirements', 'repository', 'pulls', 'issues', 'repositories', 'notes', 'activity', 'workspace', 'terminal', 'settings'];
  if (!tabs.includes(state.projectTab)) state.projectTab = 'overview';
  const repositories = data.repositories.map((repo) => `${repo.owner}/${repo.name}`).join(', ');
  const tabCounts = {
    requirements: data.requirements.length,
    repositories: data.repositories.length,
    notes: data.notes.length,
    activity: data.activity.length,
  };

  view.innerHTML = `
    <div class="page-head">
      <div class="project-title">
        <h1>${escapeHtml(project.name)}</h1>
        <div class="meta">
          <span class="mono">${escapeHtml(project.id)}</span>
          ${chip(project.status)}
          <span>Owner ${escapeHtml(operatorLabel(project.owner_id))}</span>
          <span>Reviewer ${escapeHtml(operatorLabel(project.reviewer_id))}</span>
        </div>
      </div>
      <div class="head-actions">
        <a class="btn" href="/api/reports/project/${encodeURIComponent(project.id)}" target="_blank" rel="noreferrer">Report (MD)</a>
        <a class="btn" href="/api/reports/requirements.csv?project=${encodeURIComponent(project.id)}" target="_blank" rel="noreferrer">Requirements (CSV)</a>
        <a class="btn" href="#/projects">← All projects</a>
      </div>
    </div>

    <div class="context-strip">
      <span>Repositories <strong>${escapeHtml(repositories || 'not linked')}</strong></span>
      <span>GitHub identity <strong>${escapeHtml(githubIdentityLabel(data))}</strong></span>
      <span>Branch <strong>${escapeHtml(data.workspace?.active_branch || '–')}</strong></span>
      <span>Git identity <strong>${escapeHtml(data.workspace?.git_identity_name || 'not configured')}</strong></span>
      <span>PRD <strong>${data.prd_versions[0] ? `v${data.prd_versions[0].version}` : 'none'}</strong></span>
      <span>Workspace <strong>${escapeHtml(data.workspace?.state || 'not configured')}</strong></span>
    </div>

    <div class="tabs">
      ${tabs.map((tab) => `<button class="tab ${state.projectTab === tab ? 'active' : ''}" data-tab="${tab}">${tabLabel(tab)}${tabCounts[tab] !== undefined ? `<span class="tab-count">${tabCounts[tab]}</span>` : ''}</button>`).join('')}
    </div>
    <div id="project-tab-body">${projectTabBody(data)}</div>`;
  if (state.projectTab === 'workspace') refreshGitPanel(project.id);
  if (['repository', 'pulls', 'issues'].includes(state.projectTab)) loadGithubPanel(project.id, state.projectTab);
  if (state.projectTab === 'terminal') loadTerminals(project.id);
}

function renderProjectTab() {
  const data = state.currentProject;
  if (!data) return;
  disposeTerminal();
  $$('.tab').forEach((tab) => tab.classList.toggle('active', tab.dataset.tab === state.projectTab));
  $('#project-tab-body').innerHTML = projectTabBody(data);
  if (state.projectTab === 'workspace') refreshGitPanel(data.project.id);
  if (['repository', 'pulls', 'issues'].includes(state.projectTab)) loadGithubPanel(data.project.id, state.projectTab);
  if (state.projectTab === 'terminal') loadTerminals(data.project.id);
}

function projectTabBody(data) {
  switch (state.projectTab) {
    case 'overview': return projectOverviewTab(data);
    case 'requirements': return projectRequirementsTab(data);
    case 'repository': return githubTabShell('repository');
    case 'pulls': return githubTabShell('pulls');
    case 'issues': return githubTabShell('issues');
    case 'repositories': return projectRepositoriesTab(data);
    case 'notes': return projectNotesTab(data);
    case 'activity': return `<section class="card"><h2 class="section-title">Project activity</h2>${timeline(data.activity)}</section>`;
    case 'workspace': return projectWorkspaceTab(data);
    case 'terminal': return projectTerminalTab(data);
    case 'settings': return projectSettingsTab(data);
    default: return '';
  }
}

function projectOverviewTab(data) {
  const project = data.project;
  const requirementCounts = {};
  for (const requirement of data.requirements) requirementCounts[requirement.status] = (requirementCounts[requirement.status] || 0) + 1;
  return `
    <div class="two-col">
      <div class="stack">
        <section class="card">
          <h2 class="section-title">About</h2>
          <p>${escapeHtml(project.description || 'No description recorded.')}</p>
          <div class="detail-grid">
            <div class="kv"><span class="k">Tech stack</span><span class="v">${escapeHtml(project.tech_stack.join(', ') || '–')}</span></div>
            <div class="kv"><span class="k">Students</span><span class="v">${escapeHtml(project.student_ids.join(', ') || '–')}</span></div>
            <div class="kv"><span class="k">Created</span><span class="v">${fmtDate(project.created_at)}</span></div>
            <div class="kv"><span class="k">Updated</span><span class="v">${fmtDate(project.updated_at)}</span></div>
          </div>
        </section>

        <section class="card flush">
          <div class="card-head"><h2>Requirements</h2><span class="chip neutral">${data.requirements.length}</span></div>
          ${data.requirements.length ? `
          <div class="table-wrap"><table>
            <thead><tr><th>ID</th><th>Title</th><th>Priority</th><th>Status</th></tr></thead>
            <tbody>${data.requirements.slice(0, 8).map((requirement) => `
              <tr>
                <td class="mono">${escapeHtml(requirement.id)}</td>
                <td>${escapeHtml(requirement.title)}</td>
                <td><span class="chip neutral no-dot">${escapeHtml(requirement.priority)}</span></td>
                <td>${chip(requirement.status)}</td>
              </tr>`).join('')}
            </tbody>
          </table></div>` : emptyState('No requirements imported', 'Import a PRD or add a requirement in the Requirements tab.')}
        </section>

        <section class="card flush">
          <div class="card-head"><h2>Checks</h2><button class="btn small" data-action="run-checks" data-project="${escapeHtml(project.id)}">Run checks</button></div>
          ${checksTable(data.checks)}
        </section>

        <section class="card flush">
          <div class="card-head"><h2>Milestones</h2></div>
          ${data.milestones.length ? `<div class="card-body">${milestoneList(data.milestones)}</div>` : emptyState('No milestones')}
        </section>
      </div>

      <div class="stack">
        <section class="card">
          <h2 class="section-title">Requirement states</h2>
          ${Object.keys(requirementCounts).length
            ? Object.entries(requirementCounts).map(([status, count]) => barRow(status, count, Math.max(1, ...Object.values(requirementCounts)))).join('')
            : '<p class="muted small">Nothing imported yet.</p>'}
        </section>

        <section class="card">
          <h2 class="section-title">Latest handoff</h2>
          ${data.notes[0] ? `
            <p class="small"><strong>${escapeHtml(data.notes[0].author.display_name)}</strong> · ${relTime(data.notes[0].created_at)}</p>
            <p class="small muted">${escapeHtml(data.notes[0].found)}</p>
            <p class="small">Next: ${escapeHtml(data.notes[0].next_step || '–')}</p>`
            : '<p class="muted small">No handoff notes yet.</p>'}
        </section>

        <section class="card">
          <h2 class="section-title">Open attention</h2>
          ${data.actions.filter((action) => !['resolved', 'dismissed'].includes(action.status)).length
            ? data.actions.filter((action) => !['resolved', 'dismissed'].includes(action.status)).slice(0, 5).map((action) => `
              <div class="list-row">
                <div class="lr-main"><div class="lr-title">${escapeHtml(action.title)}</div><div class="lr-sub">${escapeHtml(action.source)}</div></div>
                <span class="chip ${severityClass(action.severity)}">${escapeHtml(humanize(action.severity))}</span>
              </div>`).join('')
            : '<p class="muted small">Queue clear.</p>'}
        </section>
      </div>
    </div>`;
}

function projectRequirementsTab(data) {
  const project = data.project;
  return `
    <section class="card" style="margin-bottom:14px">
      <h2 class="section-title">Add requirement</h2>
      <form data-form="create-requirement" data-project="${escapeHtml(project.id)}" class="form-grid">
        <label>Requirement ID <input name="id" placeholder="AUTH-001" required></label>
        <label>Title <input name="title" required></label>
        <label>Priority <select name="priority"><option>P0</option><option>P1</option><option>P2</option></select></label>
        <label>PRD version <input name="prd_version" type="number" min="1" value="1"></label>
        <label style="grid-column:1/-1">Description <textarea name="description" rows="2"></textarea></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Add requirement</button></div>
      </form>
    </section>

    <section class="card flush">
      <div class="card-head"><h2>Requirements (${data.requirements.length})</h2></div>
      ${data.requirements.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>ID</th><th>Title</th><th>Priority</th><th>Status</th><th>Move to</th><th></th></tr></thead>
        <tbody>${data.requirements.map((requirement) => `
          <tr>
            <td class="mono">${escapeHtml(requirement.id)}</td>
            <td>${escapeHtml(requirement.title)}<span class="sub">PRD v${requirement.prd_version}</span></td>
            <td><span class="chip neutral no-dot">${escapeHtml(requirement.priority)}</span></td>
            <td>${chip(requirement.status)}</td>
            <td style="min-width:190px">${requirementStatusSelect(requirement.status, requirement.id)}</td>
            <td><button class="btn small" data-action="transition-requirement" data-project="${escapeHtml(project.id)}" data-req="${escapeHtml(requirement.id)}">Apply</button></td>
          </tr>`).join('')}
        </tbody>
      </table></div>` : emptyState('No requirements', 'Add one above or import a PRD version.')}
    </section>

    <section class="card" style="margin-top:14px">
      <div class="spread">
        <h2 class="section-title" style="margin:0">PRD versions</h2>
        <button class="btn small" data-action="parse-prd" data-project="${escapeHtml(project.id)}" ${data.prd_versions.length ? '' : 'disabled'}>Parse latest PRD</button>
      </div>
      ${data.prd_versions.length ? `<div class="list">${data.prd_versions.map((version) => `
        <div class="list-row"><div class="lr-main"><div class="lr-title">Version ${version.version}</div><div class="lr-sub">${escapeHtml(version.imported_by)} · ${fmtDate(version.imported_at)}</div></div><span class="chip info no-dot">v${version.version}</span></div>`).join('')}</div>`
        : '<p class="muted small">No PRD imported yet.</p>'}
      <form data-form="import-prd" data-project="${escapeHtml(project.id)}" style="margin-top:12px">
        <label>Import new PRD version <textarea name="content" rows="6" placeholder="Paste the PRD markdown (it is stored as an immutable version)"></textarea></label>
        <div class="form-actions"><button class="btn primary" type="submit">Import version</button></div>
      </form>
    </section>`;
}

function projectRepositoriesTab(data) {
  const project = data.project;
  return `
    <section class="card" style="margin-bottom:14px">
      <h2 class="section-title">Link repository</h2>
      <form data-form="link-repository" data-project="${escapeHtml(project.id)}" class="form-grid">
        <label>Owner <input name="owner" placeholder="github-org-or-user" required></label>
        <label>Repository <input name="name" placeholder="repo-name" required></label>
        <label>URL <input name="url" placeholder="https://github.com/owner/repo"></label>
        <label>Default branch <input name="default_branch" placeholder="main"></label>
        <label>Identity reference <input name="identity_ref" placeholder="identity id, e.g. github-identity-a (optional)"></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Link repository</button></div>
      </form>
    </section>

    <section class="card flush">
      <div class="card-head"><h2>Repositories (${data.repositories.length})</h2></div>
      ${data.repositories.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>Repository</th><th>Default branch</th><th>Pinned identity</th><th></th><th>Linked</th></tr></thead>
        <tbody>${data.repositories.map((repo) => `
          <tr>
            <td><span class="mono">${escapeHtml(repo.owner)}/${escapeHtml(repo.name)}</span>${repo.url ? `<span class="sub">${escapeHtml(repo.url)}</span>` : ''}</td>
            <td>${escapeHtml(repo.default_branch || '–')}</td>
            <td>
              <select data-role="repo-identity" data-repo="${escapeHtml(repo.id)}">
                <option value="">Use active identity</option>
                ${(state.githubConnections || []).map((connection) => `<option value="${escapeHtml(connection.id)}" ${repo.identity_ref === connection.id ? 'selected' : ''}>${escapeHtml(connection.login)}${connection.active ? ' (active)' : ''}${connection.connected ? '' : ' (no session)'}</option>`).join('')}
              </select>
            </td>
            <td><button class="btn small" data-action="save-repo-identity" data-project="${escapeHtml(project.id)}" data-repo="${escapeHtml(repo.id)}">Pin</button></td>
            <td class="faint">${relTime(repo.created_at)}</td>
          </tr>`).join('')}
        </tbody>
      </table></div>` : emptyState('No repositories linked', 'Link the project repository above. Credentials are never stored in project records.')}
    </section>`;
}

function projectNotesTab(data) {
  const project = data.project;
  return `
    <section class="card" style="margin-bottom:14px">
      <h2 class="section-title">New handoff note</h2>
      <form data-form="add-note" data-project="${escapeHtml(project.id)}" class="form-grid">
        <label style="grid-column:1/-1">What was inspected? <input name="inspected"></label>
        <label style="grid-column:1/-1">What was found? <textarea name="found" required></textarea></label>
        <label style="grid-column:1/-1">What action was taken? <input name="action_taken"></label>
        <label>What remains unresolved? <input name="unresolved"></label>
        <label>What should the other operator do next? <input name="next_step"></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Save handoff note</button></div>
      </form>
    </section>

    <section class="card">
      <h2 class="section-title">Handoff notes (${data.notes.length})</h2>
      ${data.notes.length ? data.notes.map((note) => `
        <div class="note">
          <div class="note-head"><span>${escapeHtml(note.author.display_name)} · ${escapeHtml(note.author.actor_type)}</span><span>${fmtDate(note.created_at)}</span></div>
          <dl>
            <dt>Inspected</dt><dd>${escapeHtml(note.inspected || '–')}</dd>
            <dt>Found</dt><dd>${escapeHtml(note.found)}</dd>
            <dt>Action taken</dt><dd>${escapeHtml(note.action_taken || '–')}</dd>
            <dt>Unresolved</dt><dd>${escapeHtml(note.unresolved || '–')}</dd>
            <dt>Next step</dt><dd>${escapeHtml(note.next_step || '–')}</dd>
          </dl>
        </div>`).join('') : emptyState('No notes yet', 'Leave context for the other operator.')}
    </section>`;
}

function projectWorkspaceTab(data) {
  const project = data.project;
  const workspace = data.workspace || {};
  return `
    <section class="card">
      <h2 class="section-title">Workspace configuration</h2>
      <p class="hint-text">Each project has an isolated working directory. Overlapping directories are rejected so one project cannot see another's files or credentials. Secrets are referenced (env refs), never stored inline.</p>
      <form data-form="update-workspace" data-project="${escapeHtml(project.id)}" class="form-grid" style="margin-top:12px">
        <label style="grid-column:1/-1">Local path <input name="local_path" value="${escapeHtml(workspace.local_path || '')}" placeholder="C:\\Projects\\project-024" required></label>
        <label>Remote <input name="remote" value="${escapeHtml(workspace.remote || '')}" placeholder="origin URL"></label>
        <label>Active branch <input name="active_branch" value="${escapeHtml(workspace.active_branch || '')}" placeholder="main"></label>
        <label>Git author name <input name="git_identity_name" value="${escapeHtml(workspace.git_identity_name || '')}"></label>
        <label>Git author email <input name="git_identity_email" value="${escapeHtml(workspace.git_identity_email || '')}"></label>
        <label>State <select name="state">
          ${['unknown', 'healthy', 'missing', 'dirty'].map((value) => `<option value="${value}" ${workspace.state === value ? 'selected' : ''}>${humanize(value)}</option>`).join('')}
        </select></label>
        <label>Dev commands <input name="dev_commands" value="${escapeHtml((workspace.dev_commands || []).join(', '))}" placeholder="cargo test, cargo run"></label>
        <label>Environment references <input name="env_refs" value="${escapeHtml((workspace.env_refs || []).join(', '))}" placeholder="DATABASE_URL, GITHUB_TOKEN"></label>
        <label style="grid-column:1/-1">Toolchain notes <textarea name="toolchain_notes" rows="2">${escapeHtml(workspace.toolchain_notes || '')}</textarea></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Save workspace</button></div>
      </form>
      <div class="row" style="margin-top:12px">
        <button class="btn" data-action="open-workspace" data-project="${escapeHtml(project.id)}" data-target="editor">Open in editor</button>
        <button class="btn" data-action="open-workspace" data-project="${escapeHtml(project.id)}" data-target="file_manager">Open folder</button>
        <button class="btn" data-action="restore-workspace" data-project="${escapeHtml(project.id)}">Restore safe context</button>
        <span class="hint-text">Restores the saved branch only when the tree is clean.</span>
      </div>
    </section>
    <div id="git-panel" data-project="${escapeHtml(project.id)}" style="margin-top:14px">Loading repository state…</div>`;
}

function githubTabShell(tab) {
  return `<div id="github-panel" data-tab="${tab}"><div class="empty">Loading GitHub data…</div></div>`;
}

async function loadGithubPanel(projectId, tab) {
  const panel = $('#github-panel');
  if (!panel) return;
  const base = `/projects/${encodeURIComponent(projectId)}/github`;
  try {
    if (tab === 'repository') {
      const data = await api(base);
      panel.innerHTML = githubIdentityStrip() + githubRepositoryHtml(projectId, data);
    } else if (tab === 'pulls') {
      const data = await api(`${base}/pulls`);
      panel.innerHTML = githubIdentityStrip() + githubPullsHtml(projectId, data.pull_requests || []);
    } else {
      const data = await api(`${base}/issues`);
      panel.innerHTML = githubIdentityStrip() + githubIssuesHtml(data.issues || []);
    }
  } catch (error) {
    panel.innerHTML = `<section class="card">
      <h2 class="section-title">GitHub not connected</h2>
      <p class="muted small">${escapeHtml(error.message)}</p>
      <div class="row" style="margin-top:12px">
        <a class="btn primary" href="#/settings">Open Settings</a>
        <span class="hint-text">Register an identity and store its token, or paste one in Settings.</span>
      </div>
    </section>`;
  }
}

function githubRepositoryHtml(projectId, data) {
  const repo = data.repository || {};
  const branches = data.branches || [];
  const checks = data.check_runs || [];
  const commits = data.commits || [];
  return `<div class="stack">
    <section class="card">
      <div class="spread">
        <div>
          <h2 class="section-title" style="margin:0">${escapeHtml(repo.full_name || 'Repository')} ${repo.private ? '<span class="chip warn">private</span>' : '<span class="chip neutral">public</span>'}</h2>
          <p class="muted small" style="margin:6px 0 0">${escapeHtml(repo.description || 'No description')}</p>
        </div>
        <div class="row">
          <button class="btn small" data-action="queue-github-refresh" data-project="${escapeHtml(projectId)}">Queue refresh</button>
          ${repo.html_url ? `<a class="btn small" href="${escapeHtml(repo.html_url)}" target="_blank" rel="noreferrer">Open on GitHub</a>` : ''}
        </div>
      </div>
      <div class="context-strip">
        <span>Default branch <strong>${escapeHtml(repo.default_branch || '–')}</strong></span>
        <span>Open issues <strong>${repo.open_issues ?? '–'}</strong></span>
        <span>Identity <strong>${escapeHtml(data.identity_ref || '–')}</strong></span>
        <span>Fetched <strong>${relTime(data.fetched_at)}</strong></span>
      </div>
    </section>
    <div class="grid-2">
      <section class="card flush">
        <div class="card-head"><h2>Branches (${branches.length})</h2></div>
        ${branches.length ? `<div class="table-wrap"><table><thead><tr><th>Branch</th><th>Commit</th><th>Protected</th></tr></thead><tbody>${branches.map((branch) => `<tr><td>${escapeHtml(branch.name)}</td><td class="mono">${escapeHtml((branch.commit_sha || '').slice(0, 10))}</td><td>${branch.protected ? 'yes' : '–'}</td></tr>`).join('')}</tbody></table></div>` : emptyState('No branches')}
      </section>
      <section class="card flush">
        <div class="card-head"><h2>Check runs (${checks.length})</h2></div>
        ${checks.length ? `<div class="table-wrap"><table><thead><tr><th>Name</th><th>Status</th><th>Conclusion</th></tr></thead><tbody>${checks.map((run) => `<tr><td>${escapeHtml(run.name)}</td><td>${escapeHtml(run.status)}</td><td>${chip(run.conclusion || 'pending')}</td></tr>`).join('')}</tbody></table></div>` : emptyState('No check runs reported')}
      </section>
    </div>
    <section class="card flush">
      <div class="card-head"><h2>Recent commits</h2></div>
      ${commits.length ? `<div class="table-wrap"><table><thead><tr><th>SHA</th><th>Message</th><th>Author</th><th>Date</th><th></th></tr></thead><tbody>${commits.map((commit) => `<tr><td class="mono">${escapeHtml((commit.sha || '').slice(0, 10))}</td><td>${escapeHtml(commit.message)}</td><td>${escapeHtml(commit.author)}</td><td class="faint">${fmtDate(commit.authored_at)}</td><td><button class="btn small" data-action="view-commit" data-project="${escapeHtml(projectId)}" data-sha="${escapeHtml(commit.sha)}">Inspect</button></td></tr>`).join('')}</tbody></table></div>` : emptyState('No commits')}
    </section>
    <section class="card">
      <h2 class="section-title">README</h2>
      ${data.readme ? `<pre>${escapeHtml(data.readme)}</pre>` : '<p class="muted small">No README returned.</p>'}
    </section>
  </div>`;
}

function githubPullsHtml(projectId, pulls) {
  return `<section class="card flush">
    <div class="card-head"><h2>Open pull requests (${pulls.length})</h2></div>
    ${pulls.length ? `<div class="table-wrap"><table>
      <thead><tr><th>#</th><th>Title</th><th>Author</th><th>Branches</th><th>Updated</th><th></th></tr></thead>
      <tbody>${pulls.map((pull) => `<tr>
        <td class="mono">#${pull.number}</td>
        <td>${escapeHtml(pull.title)} ${pull.draft ? '<span class="chip neutral">draft</span>' : ''}</td>
        <td>${escapeHtml(pull.author)}</td>
        <td class="mono">${escapeHtml(pull.head_branch)} → ${escapeHtml(pull.base_branch)}</td>
        <td class="faint">${relTime(pull.updated_at)}</td>
        <td><button class="btn small" data-action="view-pull" data-project="${escapeHtml(projectId)}" data-number="${pull.number}">Inspect</button></td>
      </tr>`).join('')}</tbody>
    </table></div>` : emptyState('No open pull requests')}
  </section>`;
}

function githubIssuesHtml(issues) {
  return `<section class="card flush">
    <div class="card-head"><h2>Open issues (${issues.length})</h2></div>
    ${issues.length ? `<div class="table-wrap"><table>
      <thead><tr><th>#</th><th>Title</th><th>Author</th><th>Labels</th><th>Updated</th></tr></thead>
      <tbody>${issues.map((issue) => `<tr>
        <td class="mono">#${issue.number}</td>
        <td>${escapeHtml(issue.title)}</td>
        <td>${escapeHtml(issue.author)}</td>
        <td>${(issue.labels || []).map((label) => `<span class="chip neutral no-dot">${escapeHtml(label)}</span>`).join(' ') || '–'}</td>
        <td class="faint">${relTime(issue.updated_at)}</td>
      </tr>`).join('')}</tbody>
    </table></div>` : emptyState('No open issues')}
  </section>`;
}

async function openPullRequest(projectId, number) {
  const data = await api(`/projects/${encodeURIComponent(projectId)}/github/pulls/${number}`);
  const detail = data.detail;
  const pull = detail.pull;
  const comments = data.comments || [];
  openModal(`Pull request #${pull.number}`, `
    <div class="stack">
      <div>
        <h3 style="margin-bottom:6px">${escapeHtml(pull.title)}</h3>
        <div class="row">
          <span class="chip ${chipClass(pull.state)}">${escapeHtml(humanize(pull.state))}</span>
          <span class="mono small">${escapeHtml(pull.head_branch)} → ${escapeHtml(pull.base_branch)}</span>
          <span class="faint small">by ${escapeHtml(pull.author)} · ${relTime(pull.updated_at)}</span>
        </div>
      </div>
      ${detail.body ? `<pre>${escapeHtml(detail.body)}</pre>` : ''}
      <div class="row">
        <span class="chip good no-dot">+${detail.additions}</span>
        <span class="chip bad no-dot">-${detail.deletions}</span>
        <span class="chip neutral no-dot">${detail.changed_files.length} file(s)</span>
      </div>
      ${detail.changed_files.map((file) => `
        <details>
          <summary class="small" style="cursor:pointer"><strong>${escapeHtml(file.filename)}</strong> <span class="muted">+${file.additions} -${file.deletions} · ${escapeHtml(file.status)}</span></summary>
          ${file.patch ? `<pre>${escapeHtml(file.patch)}</pre>` : '<p class="muted small">No patch available (binary or too large).</p>'}
        </details>`).join('')}
      ${comments.length ? `<div>
        <h3 class="small">Review comments (${comments.length})</h3>
        ${comments.map((comment) => `<div class="note">
          <div class="note-head"><span>${escapeHtml(comment.author)}${comment.path ? ` · ${escapeHtml(comment.path)}` : ''}</span><span>${relTime(comment.created_at)}</span></div>
          <p class="small" style="margin:0">${escapeHtml(comment.body)}</p>
        </div>`).join('')}
      </div>` : ''}
      <div class="form-actions">
        <a class="btn" href="${escapeHtml(pull.html_url)}" target="_blank" rel="noreferrer">Open on GitHub</a>
        <button class="btn primary" data-action="close-modal">Close</button>
      </div>
    </div>`);
}

async function openCommit(projectId, sha) {
  const data = await api(`/projects/${encodeURIComponent(projectId)}/github/commits/${encodeURIComponent(sha)}`);
  const detail = data.detail;
  openModal(`Commit ${detail.commit.sha.slice(0, 10)}`, `
    <div class="stack">
      <div>
        <h3 style="margin-bottom:4px">${escapeHtml(detail.commit.message.split('\n')[0])}</h3>
        <div class="faint small">${escapeHtml(detail.commit.author)} · ${fmtDate(detail.commit.authored_at)}</div>
      </div>
      <div class="row">
        <span class="chip good no-dot">+${detail.additions}</span>
        <span class="chip bad no-dot">-${detail.deletions}</span>
        <span class="chip neutral no-dot">${detail.files.length} file(s)</span>
      </div>
      ${detail.files.map((file) => `
        <details>
          <summary class="small" style="cursor:pointer"><strong>${escapeHtml(file.filename)}</strong> <span class="muted">+${file.additions} -${file.deletions} · ${escapeHtml(file.status)}</span></summary>
          ${file.patch ? `<pre>${escapeHtml(file.patch)}</pre>` : '<p class="muted small">No patch available (binary or too large).</p>'}
        </details>`).join('')}
      <div class="form-actions"><button class="btn primary" data-action="close-modal">Close</button></div>
    </div>`);
}

async function refreshGitPanel(projectId) {
  const panel = $('#git-panel');
  if (!panel) return;
  try {
    const [status, branches] = await Promise.all([
      api(`/projects/${encodeURIComponent(projectId)}/git/status`),
      api(`/projects/${encodeURIComponent(projectId)}/git/branches`).catch(() => []),
    ]);
    panel.innerHTML = gitPanelHtml(projectId, status, branches);
  } catch (error) {
    panel.innerHTML = `<section class="card"><h2 class="section-title">Repository status</h2><p class="muted small">${escapeHtml(error.message)}</p></section>`;
  }
}

function gitPanelHtml(projectId, status, branches) {
  const workspace = status.workspace || {};
  const repo = status.repo;
  const id = escapeHtml(projectId);
  if (!repo) {
    return `<section class="card">
      <h2 class="section-title">Repository status</h2>
      <p class="muted small">${escapeHtml(status.error || 'Repository state unavailable.')}</p>
      <p class="hint-text mono">${escapeHtml(workspace.local_path || '')}</p>
      ${status.can_clone ? `<button class="btn" data-action="git-clone" data-project="${id}">Clone linked student repository</button>` : ''}
    </section>`;
  }
  const author = repo.author_name ? `${repo.author_name} <${repo.author_email || ''}>` : 'not configured';
  return `<section class="card">
    <h2 class="section-title">Repository status</h2>
    <div class="context-strip" style="margin-top:0">
      <span>Branch <strong>${escapeHtml(repo.branch || 'detached')}</strong></span>
      <span>Changes <strong>${repo.dirty ? `${repo.staged} staged / ${repo.unstaged} unstaged / ${repo.untracked} untracked` : 'clean'}</strong></span>
      <span>Author <strong>${escapeHtml(author)}</strong></span>
      <span>Origin <strong>${escapeHtml(repo.remote_url || '–')}</strong></span>
    </div>
    <div class="row" style="margin-bottom:12px">
      <form data-form="git-checkout" data-project="${id}" class="inline-form" style="flex:1">
        <label>Switch branch <select name="branch">${(branches || []).map((branch) => `<option ${branch === repo.branch ? 'selected' : ''}>${escapeHtml(branch)}</option>`).join('')}</select></label>
        <button class="btn" type="submit">Switch</button>
      </form>
      <form data-form="git-create-branch" data-project="${id}" class="inline-form" style="flex:1">
        <label>New branch <input name="name" placeholder="feature/name" required></label>
        <button class="btn" type="submit">Create</button>
      </form>
    </div>
    <div class="row" style="margin-bottom:12px">
      <button class="btn" data-action="git-stage" data-project="${id}">Stage all</button>
      <button class="btn" data-action="git-fetch" data-project="${id}">Fetch</button>
      <button class="btn" data-action="git-pull" data-project="${id}">Pull fast-forward</button>
      <button class="btn" data-action="git-push" data-project="${id}">Push</button>
      <button class="btn" data-action="git-diff" data-project="${id}">Show diff &amp; log</button>
    </div>
    <div id="git-diff" class="hidden"></div>
    <form data-form="git-commit" data-project="${id}">
      <label>Commit message <input name="message" placeholder="Describe the change" required></label>
      <div class="form-actions"><button class="btn primary" type="submit">Commit (identity verified)</button></div>
    </form>
    <details style="margin-top:12px">
      <summary class="muted small" style="cursor:pointer">Destructive operations</summary>
      <form data-form="git-reset" data-project="${id}" class="form-grid" style="margin-top:10px">
        <label>Reset target <input name="target" value="HEAD"></label>
        <label>Reason <input name="reason" required placeholder="Why is this needed?"></label>
        <label class="inline" style="grid-column:1/-1"><input type="checkbox" name="confirm"> I understand uncommitted work will be lost</label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn danger" type="submit">Hard reset</button></div>
      </form>
    </details>
  </section>`;
}

function projectTerminalTab(data) {
  const project = data.project;
  return `<div class="stack">
    <section class="card flush">
      <div class="card-head"><h2>Terminal sessions</h2><button class="btn small" data-action="new-terminal" data-project="${escapeHtml(project.id)}">New session</button></div>
      <div id="terminal-sessions" class="card-body"><div class="empty">Loading…</div></div>
    </section>
    <section class="card" id="terminal-card" style="display:none">
      <div class="card-head"><h2 id="terminal-title">Terminal</h2><button class="btn small" data-action="close-terminal">Detach</button></div>
      <div id="terminal" class="terminal-screen"></div>
    </section>
    <p class="hint-text">Sessions run a real shell inside the project workspace. Detaching does not stop the process; use Stop to terminate it. Output is logged under the cockpit data directory for diagnostics.</p>
  </div>`;
}

async function loadTerminals(projectId) {
  const container = $('#terminal-sessions');
  if (!container) return;
  try {
    const sessions = await api(`/projects/${encodeURIComponent(projectId)}/terminal`);
    state.terminals = sessions;
    container.innerHTML = sessions.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>Session</th><th>Directory</th><th>Status</th><th>Created</th><th></th></tr></thead>
        <tbody>${sessions.map((session) => `
          <tr>
            <td>${escapeHtml(session.label)}<span class="sub mono">${escapeHtml(session.id)}</span></td>
            <td class="mono">${escapeHtml(session.working_directory)}</td>
            <td>${chip(session.alive ? 'healthy' : 'done')}</td>
            <td class="faint">${relTime(session.created_at)}</td>
            <td class="row" style="justify-content:flex-end">
              <button class="btn small" data-action="attach-terminal" data-project="${escapeHtml(projectId)}" data-id="${escapeHtml(session.id)}" ${session.alive ? '' : 'disabled'}>Attach</button>
              <button class="btn small danger" data-action="stop-terminal" data-project="${escapeHtml(projectId)}" data-id="${escapeHtml(session.id)}" ${session.alive ? '' : 'disabled'}>Stop</button>
            </td>
          </tr>`).join('')}
        </tbody>
      </table></div>`
      : emptyState('No terminal sessions', 'Create one to open a shell in the project workspace.');
  } catch (error) {
    container.innerHTML = `<div class="empty">${escapeHtml(error.message)}</div>`;
  }
}

function attachTerminal(projectId, session) {
  disposeTerminal();
  if (typeof Terminal === 'undefined' || typeof FitAddon === 'undefined') {
    toast('Terminal assets failed to load', 'error');
    return;
  }
  $('#terminal-card').style.display = '';
  $('#terminal-title').textContent = `${session.label} · ${session.working_directory}`;
  const cssColor = (token) => getComputedStyle(document.documentElement).getPropertyValue(token).trim();
  const term = new Terminal({
    convertEol: true,
    cursorBlink: true,
    fontFamily: 'Cascadia Code, Consolas, monospace',
    fontSize: 13,
    scrollback: 5000,
    theme: {
      background: cssColor('--bg'),
      foreground: cssColor('--text'),
      cursor: cssColor('--accent'),
      selectionBackground: cssColor('--panel-3'),
      black: cssColor('--rail'),
      red: cssColor('--bad'),
      green: cssColor('--good'),
      yellow: cssColor('--warn'),
      blue: cssColor('--info'),
      magenta: cssColor('--accent-strong'),
      cyan: cssColor('--good'),
      white: cssColor('--text'),
      brightBlack: cssColor('--faint'),
      brightRed: cssColor('--bad'),
      brightGreen: cssColor('--good'),
      brightYellow: cssColor('--warn'),
      brightBlue: cssColor('--info'),
      brightMagenta: cssColor('--accent-strong'),
      brightCyan: cssColor('--good'),
      brightWhite: cssColor('--text'),
    },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open($('#terminal'));
  fit.fit();

  const protocol = location.protocol === 'https:' ? 'wss' : 'ws';
  const socket = new WebSocket(`${protocol}://${location.host}/api/terminal/${encodeURIComponent(session.id)}/ws`);
  socket.binaryType = 'arraybuffer';
  socket.onmessage = (event) => {
    if (event.data instanceof ArrayBuffer) term.write(new Uint8Array(event.data));
    else term.write(event.data);
  };
  socket.onopen = () => {
    term.onData((input) => {
      if (socket.readyState === WebSocket.OPEN) socket.send(input);
    });
    api(`/terminal/${encodeURIComponent(session.id)}/resize`, {
      method: 'POST',
      body: JSON.stringify({ cols: term.cols, rows: term.rows }),
    }).catch(() => {});
  };
  socket.onclose = () => term.write('\r\n\x1b[33m[connection closed]\x1b[0m\r\n');

  const onWindowResize = () => {
    try { fit.fit(); } catch { /* terminal hidden */ }
  };
  window.addEventListener('resize', onWindowResize);
  term.onResize(({ cols, rows }) => {
    api(`/terminal/${encodeURIComponent(session.id)}/resize`, {
      method: 'POST',
      body: JSON.stringify({ cols, rows }),
    }).catch(() => {});
  });
  state.terminal = { term, fit, socket, sessionId: session.id, projectId, onWindowResize };
}

function disposeTerminal() {
  const active = state.terminal;
  if (!active) return;
  state.terminal = null;
  try { active.socket.close(); } catch { /* already closed */ }
  try { active.term.dispose(); } catch { /* already disposed */ }
  window.removeEventListener('resize', active.onWindowResize);
}

function projectSettingsTab(data) {
  const project = data.project;
  return `
    <section class="card">
      <h2 class="section-title">Project settings</h2>
      <form data-form="update-project" data-project="${escapeHtml(project.id)}" class="form-grid">
        <label>Name <input name="name" value="${escapeHtml(project.name)}" required></label>
        <label>Status <select name="status">${statusSelect(project.status)}</select></label>
        <label>Owner <select name="owner_id">
          <option value="">unassigned</option>
          ${(state.authStatus?.operators || []).map((operator) => `<option value="${escapeHtml(operator.operator_id)}" ${operator.operator_id === project.owner_id ? 'selected' : ''}>${escapeHtml(operator.display_name)}</option>`).join('')}
        </select></label>
        <label>Reviewer <select name="reviewer_id">
          <option value="">unassigned</option>
          ${(state.authStatus?.operators || []).map((operator) => `<option value="${escapeHtml(operator.operator_id)}" ${operator.operator_id === project.reviewer_id ? 'selected' : ''}>${escapeHtml(operator.display_name)}</option>`).join('')}
        </select></label>
        <label style="grid-column:1/-1">Tech stack <input name="tech_stack" value="${escapeHtml(project.tech_stack.join(', '))}"></label>
        <label style="grid-column:1/-1">Description <textarea name="description" rows="3">${escapeHtml(project.description)}</textarea></label>
        <label style="grid-column:1/-1">Notes <textarea name="notes" rows="3">${escapeHtml(project.notes)}</textarea></label>
        <label class="inline" style="grid-column:1/-1"><input type="checkbox" name="archived" ${project.archived ? 'checked' : ''}> Archived</label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Save project</button></div>
      </form>
    </section>

    <section class="card" style="margin-top:14px">
      <h2 class="section-title">Operator access</h2>
      ${data.access && data.access.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>Operator</th><th>Role</th><th></th></tr></thead>
        <tbody>${data.access.map((entry) => `
          <tr>
            <td class="mono">${escapeHtml(entry.operator_id)}</td>
            <td>${chip(entry.role)}</td>
            <td class="row" style="justify-content:flex-end"><button class="btn small danger" data-action="revoke-access" data-project="${escapeHtml(project.id)}" data-operator="${escapeHtml(entry.operator_id)}">Remove</button></td>
          </tr>`).join('')}
        </tbody>
      </table></div>` : '<p class="muted small">No explicit roles: shared legacy access (both operators are owners).</p>'}
      <form data-form="grant-access" data-project="${escapeHtml(project.id)}" class="inline-form" style="margin-top:12px">
        <label>Operator <select name="operator_id">${(data.operators || []).map((operator) => `<option value="${escapeHtml(operator.operator_id)}">${escapeHtml(operator.display_name)}</option>`).join('')}</select></label>
        <label>Role <select name="role"><option value="reviewer">Reviewer</option><option value="owner">Owner</option><option value="viewer">Viewer</option></select></label>
        <button class="btn primary" type="submit">Grant</button>
      </form>
      <p class="hint-text">All signed-in operators can view the shared registry; roles control changes. Only owners can manage access, and the last owner cannot be removed.</p>
    </section>`;
}

/* -------------------------------------------------------------- attention */

async function renderAttention(view) {
  const actions = await api('/actions');
  const open = actions.filter((action) => !['resolved', 'dismissed'].includes(action.status));
  const closed = actions.filter((action) => ['resolved', 'dismissed'].includes(action.status));
  view.innerHTML = `
    <div class="page-head"><div><h1>Attention queue</h1><p>One shared queue. Deduplicated so the same unresolved failure does not pile up.</p></div></div>
    <section class="card flush">
      <div class="card-head"><h2>Open (${open.length})</h2></div>
      ${open.length ? actionTable(open, true) : emptyState('Queue is clear', 'Nothing needs attention right now.')}
    </section>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>Closed (${closed.length})</h2></div>
      ${closed.length ? actionTable(closed, false) : emptyState('No closed items')}
    </section>`;
}

function actionTable(actions, showControls) {
  return `
    <div class="table-wrap"><table>
      <thead><tr><th>Item</th><th>Project</th><th>Severity</th><th>Status</th><th>Updated</th>${showControls ? '<th></th>' : ''}</tr></thead>
      <tbody>${actions.map((action) => `
        <tr>
          <td>${escapeHtml(action.title)}<span class="sub mono">${escapeHtml(action.source)}</span></td>
          <td class="mono">${escapeHtml(action.project_id)}</td>
          <td><span class="chip ${severityClass(action.severity)}">${escapeHtml(humanize(action.severity))}</span></td>
          <td>${chip(action.status)}</td>
          <td class="faint">${relTime(action.updated_at)}</td>
          ${showControls ? `<td class="row" style="justify-content:flex-end">
            ${action.status === 'open' ? `<button class="btn small" data-action="ack-action" data-id="${escapeHtml(action.id)}">Acknowledge</button>` : ''}
            <button class="btn small" data-action="resolve-action" data-id="${escapeHtml(action.id)}">Resolve</button>
            <button class="btn small danger" data-action="dismiss-action" data-id="${escapeHtml(action.id)}">Dismiss</button>
          </td>` : ''}
        </tr>`).join('')}
      </tbody>
    </table></div>`;
}

/* --------------------------------------------------------------- activity */

async function renderActivity(view) {
  const events = await api('/activity?limit=200');
  view.innerHTML = `
    <div class="page-head"><div><h1>Activity</h1><p>Attributable operational history: operators, automation, and agents are always distinguished.</p></div>
      <div class="head-actions"><a class="btn" href="/api/reports/activity.csv" target="_blank" rel="noreferrer">Export CSV</a></div>
    </div>
    <section class="card">${timeline(events)}</section>`;
}

/* ------------------------------------------------------------- workspaces */

async function renderWorkspaces(view) {
  const workspaces = await api('/workspaces');
  view.innerHTML = `
    <div class="page-head"><div><h1>Workspaces</h1><p>Local working directories bound to project IDs. Configure them inside a project.</p></div></div>
    <section class="card flush">
      <div class="card-head"><h2>Configured workspaces (${workspaces.length})</h2></div>
      ${workspaces.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>Project</th><th>Path</th><th>Branch</th><th>Identity</th><th>State</th><th>Last opened</th></tr></thead>
        <tbody>${workspaces.map((workspace) => `
          <tr>
            <td><a class="mono" href="#/project/${encodeURIComponent(workspace.project_id)}">${escapeHtml(workspace.project_id)}</a></td>
            <td class="mono">${escapeHtml(workspace.local_path)}</td>
            <td>${escapeHtml(workspace.active_branch || '–')}</td>
            <td>${escapeHtml(workspace.git_identity_name || '–')}</td>
            <td>${chip(workspace.state)}</td>
            <td class="faint">${relTime(workspace.last_opened_at)}</td>
          </tr>`).join('')}
        </tbody>
      </table></div>` : emptyState('No workspaces configured', 'Open a project and fill in the Workspace tab.')}
    </section>`;
}

/* ------------------------------------------------------------ automations */

async function renderAutomations(view) {
  const [sync, conflicts, checks, jobs, projects, bulkRuns, agentSessions, agentApprovals] = await Promise.all([
    api('/sync/status'),
    api('/sync/conflicts'),
    api('/checks'),
    api('/github/jobs'),
    api('/projects'),
    api('/bulk/runs'),
    api('/agent/sessions'),
    api('/agent/approvals?status=pending'),
  ]);
  const latestByCheck = {};
  checks.latest_runs
    .slice()
    .sort((a, b) => new Date(b.started_at) - new Date(a.started_at))
    .forEach((run) => { if (!latestByCheck[run.check_id]) latestByCheck[run.check_id] = run; });
  view.innerHTML = `
    <div class="page-head"><div><h1>Automations</h1><p>Background checks, GitHub jobs, bulk runs, and synchronization state.</p></div></div>
    <div class="stat-grid">
      ${statCard('Pending events', sync.pending_events, 'waiting to reach the peer', '', 'OUT')}
      ${statCard('Synced events', sync.synced_events, 'handed to transport', '', 'SYN')}
      ${statCard('Pending inbox', sync.pending_inbox, 'out-of-order events held', '', 'IN')}
      ${statCard('Open conflicts', sync.open_conflicts, 'need a human decision', sync.open_conflicts ? 'alert' : '', 'CNF')}
    </div>
    <div class="grid-2">
      <section class="card">
        <h2 class="section-title">Sync state</h2>
        <div class="list">
          <div class="list-row"><div class="lr-main"><div class="lr-title">Last synchronization</div><div class="lr-sub">${sync.last_sync_at ? fmtDate(sync.last_sync_at) : 'never'}</div></div><span class="chip ${sync.last_sync_at ? 'good' : 'neutral'}">${sync.last_sync_at ? 'seen' : 'never'}</span></div>
          <div class="list-row"><div class="lr-main"><div class="lr-title">Peer name</div><div class="lr-sub">Transport identity for file exchange</div></div><span class="chip info no-dot">${escapeHtml(sync.peer_name || 'not set')}</span></div>
        </div>
        <p class="hint-text" style="margin-top:12px">Exchange runs from Settings → Synchronization. The event protocol is provider-independent: the peer-directory transport here can be replaced by Tailscale or a Cloudflare relay adapter.</p>
      </section>
      <section class="card">
        <h2 class="section-title">Background jobs</h2>
        <div class="list">
          <div class="list-row"><div class="lr-main"><div class="lr-title">Scheduler</div><div class="lr-sub">Deterministic checks every 15 minutes while serving</div></div><span class="chip good">enabled</span></div>
          <div class="list-row"><div class="lr-main"><div class="lr-title">GitHub job worker</div><div class="lr-sub">Durable queue with retry and rate-limit delays</div></div><span class="chip good">enabled</span></div>
          <div class="list-row"><div class="lr-main"><div class="lr-title">Backup verification</div><div class="lr-sub">Run on demand from Settings</div></div><span class="chip good">available</span></div>
        </div>
      </section>
    </div>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>Check catalog (${checks.definitions.length})</h2><button class="btn small" data-action="run-all-checks">Run all checks</button></div>
      <div class="table-wrap"><table>
        <thead><tr><th>Check</th><th>Kind</th><th>GitHub</th><th>Latest result</th><th>Project</th><th>Evidence</th><th>Last run</th></tr></thead>
        <tbody>${checks.definitions.map((definition) => {
          const run = latestByCheck[definition.id];
          return `<tr>
            <td>${escapeHtml(definition.name)}<span class="sub mono">${escapeHtml(definition.id)}</span></td>
            <td>${escapeHtml(definition.kind)}</td>
            <td>${definition.requires_github ? 'required' : '–'}</td>
            <td>${run ? chip(run.result) : '<span class="chip neutral">never run</span>'}</td>
            <td class="mono">${escapeHtml(run ? run.project_id : '–')}</td>
            <td class="muted">${escapeHtml(run ? (run.evidence || run.error || '–') : '–')}</td>
            <td class="faint">${run ? relTime(run.started_at) : '–'}</td>
          </tr>`;
        }).join('')}</tbody>
      </table></div>
    </section>
    <section class="card" style="margin-top:14px">
      <h2 class="section-title">Bulk checks</h2>
      <form data-form="bulk-checks">
        <label>Projects
          <select name="project_ids" multiple size="5">
            ${projects.map((project) => `<option value="${escapeHtml(project.id)}">${escapeHtml(project.name)} (${escapeHtml(project.id)})</option>`).join('')}
          </select>
        </label>
        <div class="form-actions">
          <button class="btn" type="submit" name="mode" value="preview">Preview (dry run)</button>
          <button class="btn primary" type="submit" name="mode" value="run">Run checks</button>
        </div>
      </form>
    </section>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>Bulk runs (${bulkRuns.length})</h2></div>
      ${bulkRuns.length ? `<div class="table-wrap"><table>
        <thead><tr><th>Run</th><th>Status</th><th>Progress</th><th>Created</th><th></th></tr></thead>
        <tbody>${bulkRuns.map(({ run, progress }) => `<tr>
          <td class="mono">${escapeHtml(run.id)}</td>
          <td>${chip(run.status)}</td>
          <td>${progress.succeeded}/${progress.total()} done${progress.failed ? `, ${progress.failed} failed` : ''}</td>
          <td class="faint">${relTime(run.created_at)}</td>
          <td class="row" style="justify-content:flex-end">
            ${['pending', 'running'].includes(run.status) ? `<button class="btn small" data-action="execute-bulk-run" data-id="${escapeHtml(run.id)}">Run now</button><button class="btn small danger" data-action="cancel-bulk-run" data-id="${escapeHtml(run.id)}">Cancel</button>` : ''}
            ${['failed', 'cancelled'].includes(run.status) && progress.failed + progress.cancelled > 0 ? `<button class="btn small" data-action="retry-bulk-run" data-id="${escapeHtml(run.id)}">Retry failed</button>` : ''}
          </td>
        </tr>`).join('')}</tbody>
      </table></div>` : emptyState('No bulk runs yet', 'Preview or run checks across several projects above.')}
    </section>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>GitHub request queue (${jobs.length})</h2><button class="btn small" data-action="drain-github-jobs">Drain now</button></div>
      ${jobs.length ? `<div class="table-wrap"><table>
        <thead><tr><th>Job</th><th>Project</th><th>Status</th><th>Attempts</th><th>Last error</th><th>Created</th><th></th></tr></thead>
        <tbody>${jobs.map((job) => `<tr>
          <td><span class="mono">${escapeHtml(job.kind)}</span><span class="sub mono">${escapeHtml(job.id)}</span></td>
          <td class="mono">${escapeHtml(job.project_id || '–')}</td>
          <td>${chip(job.status)}</td>
          <td class="num">${job.attempts}/${job.max_attempts}</td>
          <td class="muted">${escapeHtml(job.last_error || '–')}</td>
          <td class="faint">${relTime(job.created_at)}</td>
          <td class="row" style="justify-content:flex-end">${['pending', 'running'].includes(job.status) ? `<button class="btn small danger" data-action="cancel-github-job" data-id="${escapeHtml(job.id)}">Cancel</button>` : ''}</td>
        </tr>`).join('')}</tbody>
      </table></div>` : emptyState('No GitHub jobs', 'Queue a repository refresh from a project’s Repository tab.')}
    </section>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>Agent approvals (${agentApprovals.length})</h2></div>
      ${agentApprovals.length ? `<div class="table-wrap"><table>
        <thead><tr><th>Tool</th><th>Session</th><th>Arguments</th><th>Requested</th><th></th></tr></thead>
        <tbody>${agentApprovals.map((approval) => `<tr>
          <td class="mono">${escapeHtml(approval.tool_name)}</td>
          <td class="mono">${escapeHtml(approval.session_id)}</td>
          <td class="muted mono small">${escapeHtml(JSON.stringify(approval.arguments))}</td>
          <td class="faint">${relTime(approval.created_at)}</td>
          <td class="row" style="justify-content:flex-end">
            <button class="btn small primary" data-action="approve-agent-approval" data-id="${escapeHtml(approval.id)}">Approve</button>
            <button class="btn small danger" data-action="deny-agent-approval" data-id="${escapeHtml(approval.id)}">Deny</button>
          </td>
        </tr>`).join('')}</tbody>
      </table></div>` : emptyState('No pending approvals', 'Mutating agent tools wait here for an operator decision.')}
    </section>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>Agent sessions (${agentSessions.length})</h2></div>
      ${agentSessions.length ? `<div class="table-wrap"><table>
        <thead><tr><th>Session</th><th>Agent</th><th>Project</th><th>Tools</th><th>Status</th><th>Started</th><th></th></tr></thead>
        <tbody>${agentSessions.map((session) => `<tr>
          <td class="mono">${escapeHtml(session.id)}</td>
          <td>${escapeHtml(session.agent_name)}</td>
          <td class="mono">${escapeHtml(session.project_id)}</td>
          <td class="muted small">${escapeHtml((session.allowed_tools || []).join(', '))}</td>
          <td>${chip(session.status)}</td>
          <td class="faint">${relTime(session.started_at)}</td>
          <td class="row" style="justify-content:flex-end">
            <button class="btn small" data-action="inspect-agent-session" data-id="${escapeHtml(session.id)}">Inspect</button>
            ${session.status === 'active' ? `<button class="btn small danger" data-action="end-agent-session" data-id="${escapeHtml(session.id)}">End</button>` : ''}
          </td>
        </tr>`).join('')}</tbody>
      </table></div>` : emptyState('No agent sessions', 'Start one with: poc mcp --project <id>')}
    </section>
    <section class="card flush" style="margin-top:14px">
      <div class="card-head"><h2>Open conflicts (${conflicts.length})</h2></div>
      ${conflicts.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>Entity</th><th>Local v</th><th>Incoming v</th><th>Detected</th><th></th></tr></thead>
        <tbody>${conflicts.map((conflict) => `
          <tr>
            <td><span class="mono">${escapeHtml(conflict.entity_type)} ${escapeHtml(conflict.entity_id)}</span></td>
            <td class="num">${conflict.local_version}</td>
            <td class="num">${conflict.incoming_version}</td>
            <td class="faint">${relTime(conflict.created_at)}</td>
            <td class="row" style="justify-content:flex-end">
              <button class="btn small" data-action="resolve-conflict" data-id="${conflict.id}" data-resolution="keep_local">Keep local</button>
              <button class="btn small primary" data-action="resolve-conflict" data-id="${conflict.id}" data-resolution="accept_remote">Accept remote</button>
            </td>
          </tr>`).join('')}
        </tbody>
      </table></div>` : emptyState('No open conflicts', 'Concurrent edits would appear here for a manual decision.')}
    </section>`;
}

/* ---------------------------------------------------------------- settings */

async function renderSettings(view) {
  const [health, connections, sync, integration, broker, providers] = await Promise.all([
    api('/health'),
    api('/github/connections'),
    api('/sync/status'),
    api('/integration-settings'),
    api('/broker/status'),
    api('/provider-health'),
  ]);
  const credentialPlaceholder = (presence) => presence === null
    ? 'Credential store unavailable'
    : presence ? 'set — paste to replace' : 'not set';
  view.innerHTML = `
    <div class="page-head"><div><h1>Settings</h1><p>Identities, synchronization, backup, and diagnostics. Secrets live in the OS credential store.</p></div></div>

    <section class="card" style="margin-bottom:14px">
      <h2 class="section-title">Your operator account</h2>
      <p class="hint-text">Choose the name your teammate will see in activity, project access, and handoffs.</p>
      <form data-form="operator-profile" class="inline-form">
        <label>Display name <input name="display_name" value="${escapeHtml(state.currentOperator?.display_name || '')}" maxlength="80" required></label>
        <button class="btn primary" type="submit">Save name</button>
      </form>
    </section>

    <div class="grid-2">
      <section class="card">
        <h2 class="section-title">System health</h2>
        <div class="list">
          <div class="list-row"><div class="lr-main"><div class="lr-title">Local database</div><div class="lr-sub mono">${escapeHtml(health.data_dir)}</div></div><span class="chip ${health.integrity === 'ok' ? 'good' : 'bad'}">${escapeHtml(health.integrity)}</span></div>
          <div class="list-row"><div class="lr-main"><div class="lr-title">Schema version</div><div class="lr-sub">Versioned migrations</div></div><span class="chip info no-dot">${health.schema_version}</span></div>
          <div class="list-row"><div class="lr-main"><div class="lr-title">Application version</div><div class="lr-sub">Local-first, single operator instance</div></div><span class="chip neutral no-dot">${escapeHtml(health.app_version)}</span></div>
          <div class="list-row"><div class="lr-main"><div class="lr-title">Operator device</div><div class="lr-sub">Attribution on events and activity from this install</div></div><span class="chip info no-dot mono">${escapeHtml(health.device_id || 'not assigned')}</span></div>
        </div>
        <div class="row" style="margin-top:12px">
          <button class="btn" data-action="backup">Create verified backup</button>
          <a class="btn" href="/api/export" target="_blank" rel="noreferrer">Export JSON</a>
          <button class="btn" data-action="diagnostics">Diagnostics</button>
        </div>
      </section>

      <section class="card">
        <h2 class="section-title">Synchronization</h2>
        <p class="hint-text">Each operator keeps a local database. Sync uses the configured Cloudflare relay first, then falls back to the private Tailscale peer if the relay fails.</p>
        <form data-form="sync-exchange" class="stack" style="margin-top:12px">
          <label>Peer directory <input name="directory" placeholder="C:\\Sync\\cockpit-peer" required></label>
          <label>This machine's peer name <input name="peer_name" value="${escapeHtml(sync.peer_name || 'operator-a')}" required></label>
          <div class="form-actions"><button class="btn primary" type="submit">Exchange events</button></div>
        </form>
        <div class="divider"></div>
        <div class="small muted">Pending events: <strong>${sync.pending_events}</strong> · Inbox held: <strong>${sync.pending_inbox}</strong> · Conflicts: <strong>${sync.open_conflicts}</strong></div>
        <div class="row" style="margin-top:10px">
          <button class="btn primary" data-action="sync-now" ${integration.relay_url || integration.peer_sync_url && integration.peer_sync_token_set ? '' : 'disabled'}>Sync now (automatic fallback)</button>
          <button class="btn" data-action="run-http-sync" ${integration.peer_sync_url && integration.peer_sync_token_set ? '' : 'disabled'}>Run peer sync</button>
          <button class="btn" data-action="run-relay-sync" ${integration.relay_url ? '' : 'disabled'}>Run relay sync</button>
        </div>
        <p class="hint-text" style="margin-top:6px">Uses the URLs and tokens saved above. Peer sync is Tailscale-ready; relay sync needs the Cloudflare relay deployed.</p>
      </section>
    </div>

    <section class="card" style="margin-top:14px">
      <h2 class="section-title">Integration configuration</h2>
      <p class="hint-text">Paste credentials here. Secrets are write-only: they are stored in the OS credential store and shown only as “set” or “not set”.</p>
      <form data-form="integration-settings" class="form-grid" style="margin-top:12px">
        <label>GitHub OAuth client ID <input name="github_client_id" value="${escapeHtml(integration.github_client_id || '')}" placeholder="Iv1..."></label>
        <label>Editor command <input name="editor_command" value="${escapeHtml(integration.editor_command || '')}" placeholder="code"></label>
        <label>Relay URL <input name="relay_url" value="${escapeHtml(integration.relay_url || '')}" placeholder="wss://relay.example/relay"></label>
        <label>Peer sync URL <input name="peer_sync_url" value="${escapeHtml(integration.peer_sync_url || '')}" placeholder="http://100.x.y.z:8787"></label>
        <label>Broker URL <input name="broker_url" value="${escapeHtml(integration.broker_url || '')}" placeholder="http://100.x.y.z:8790"></label>
        <label>Listen host <input name="serve_host" value="${escapeHtml(integration.serve_host || '')}" placeholder="127.0.0.1 or Tailscale IP"></label>
        <label>Listen port <input name="serve_port" value="${escapeHtml(integration.serve_port || '')}" placeholder="8787"></label>
        <div class="form-actions" style="grid-column:1/-1"><button class="btn" type="submit">Save configuration</button></div>
      </form>
      <p class="hint-text" style="margin-top:6px">Listen address changes take effect after restarting <code>poc serve</code>. Bind a Tailscale address only on a private network.</p>
      <div class="divider"></div>
      <form data-form="integration-secrets" class="form-grid">
        <label>GitHub OAuth client secret <input type="password" name="github_client_secret" autocomplete="off" placeholder="${credentialPlaceholder(integration.github_client_secret_set)}"></label>
        <label>Relay token <input type="password" name="relay_token" autocomplete="off" placeholder="${credentialPlaceholder(integration.relay_token_set)}"></label>
        <label>Peer sync token <input type="password" name="peer_sync_token" autocomplete="off" placeholder="${credentialPlaceholder(integration.peer_sync_token_set)}"></label>
        <label>Peer accept token <input type="password" name="peer_accept_token" autocomplete="off" placeholder="${credentialPlaceholder(integration.peer_accept_token_set)}"></label>
        <div class="form-actions" style="grid-column:1/-1">
          <button class="btn primary" type="submit">Store secrets</button>
          <button class="btn" type="button" data-action="generate-peer-token">Generate peer accept token</button>
          <button class="btn" type="button" data-action="clear-secret" data-key="github_client_secret">Clear GitHub secret</button>
          <button class="btn" type="button" data-action="clear-secret" data-key="relay_token">Clear relay token</button>
          <button class="btn" type="button" data-action="clear-secret" data-key="peer_sync_token">Clear peer token</button>
        </div>
      </form>
    </section>

    <section class="card" style="margin-top:14px">
      <h2 class="section-title">Authorization broker</h2>
      <p class="hint-text">The broker holds student GitHub credentials. This cockpit stores only your operator token and receives one-time Git leases. When the broker is unreachable, brokered operations fail closed.</p>
      <div class="list" style="margin-top:10px">
        <div class="list-row"><div class="lr-main"><div class="lr-title">Configured</div><div class="lr-sub mono">${escapeHtml(broker.broker_url || 'not set')}</div></div><span class="chip ${broker.configured ? 'good' : 'neutral'} no-dot">${broker.configured ? 'yes' : 'no'}</span></div>
        <div class="list-row"><div class="lr-main"><div class="lr-title">Operator token</div><div class="lr-sub">Stored in the OS credential store, never in the database</div></div><span class="chip ${broker.operator_token_set ? 'good' : 'neutral'} no-dot">${broker.operator_token_set === null ? 'unavailable' : broker.operator_token_set ? 'set' : 'not set'}</span></div>
        <div class="list-row"><div class="lr-main"><div class="lr-title">Reachable</div><div class="lr-sub">${escapeHtml(broker.error || 'Health check')}</div></div><span class="chip ${broker.reachable ? 'good' : 'bad'} no-dot">${broker.reachable ? 'yes' : 'no'}</span></div>
      </div>
      <form data-form="broker-token" class="form-grid" style="margin-top:12px">
        <label>Operator broker token <input type="password" name="token" autocomplete="off" placeholder="${credentialPlaceholder(broker.operator_token_set)}"></label>
        <div class="form-actions" style="grid-column:1/-1">
          <button class="btn primary" type="submit">Store broker token</button>
          <button class="btn" type="button" data-action="clear-broker-token">Clear token</button>
        </div>
      </form>
      <p class="hint-text" style="margin-top:6px">Use a token issued by <code>poc-broker create-token --operator ...</code> on the broker host.</p>
    </section>

    <section class="card" style="margin-top:14px">
      <h2 class="section-title">Provider health (separate per provider)</h2>
      <p class="hint-text">Each provider is reported on its own. “Unvalidated” means configured locally but no live check has been performed.</p>
      <div class="list" style="margin-top:10px">
        ${Object.entries(providers.providers).map(([name, info]) => `
        <div class="list-row">
          <div class="lr-main"><div class="lr-title">${escapeHtml(humanize(name))}</div><div class="lr-sub">${escapeHtml(info.detail)}${info.last_attempt_at ? ` · ${escapeHtml(fmtDate(info.last_attempt_at))}` : ''}</div></div>
          <span class="chip ${info.status === 'ok' ? 'good' : info.status === 'degraded' ? 'bad' : 'neutral'} no-dot">${escapeHtml(info.status)}</span>
        </div>`).join('')}
      </div>
    </section>

    <section class="card flush" style="margin-top:14px">
      <div class="card-head">
        <h2>GitHub identities (${connections.length})</h2>
        <button class="btn small" data-action="reload-github-connections">Reload sessions</button>
      </div>
      ${connections.length ? `
      <div class="table-wrap"><table>
        <thead><tr><th>Identity</th><th>Operator</th><th>Login</th><th>Kind</th><th>Credential ref</th><th>Session</th><th>Active</th><th></th></tr></thead>
        <tbody>${connections.map((identity) => `
          <tr>
            <td class="mono">${escapeHtml(identity.id)}</td>
            <td>${escapeHtml(identity.operator_id)}</td>
            <td>${escapeHtml(identity.login)}</td>
            <td>${escapeHtml(identity.app_kind)}</td>
            <td class="mono">${escapeHtml(identity.credential_ref)}</td>
            <td>${identity.connected ? '<span class="chip good">stored</span>' : '<span class="chip neutral">none</span>'}</td>
            <td>${identity.active ? '<span class="chip info">active</span>' : identity.connected ? `<button class="btn small" data-action="activate-identity" data-id="${escapeHtml(identity.id)}">Activate</button>` : '–'}</td>
            <td class="row" style="justify-content:flex-end">
              <button class="btn small" data-action="set-identity-token" data-id="${escapeHtml(identity.id)}">Set token</button>
              <button class="btn small" data-action="reinspect-identity" data-id="${escapeHtml(identity.id)}">Re-inspect</button>
            </td>
          </tr>`).join('')}
        </tbody>
      </table></div>` : emptyState('No GitHub identities', 'Register identity metadata below. Tokens are never entered into project records.')}
      <div class="card-body">
        <form data-form="register-identity" class="form-grid">
          <label>Identity ID <input name="id" placeholder="github-identity-a" required></label>
          <label>Operator <select name="operator_id">${(state.authStatus?.operators || []).map((operator) => `<option value="${escapeHtml(operator.operator_id)}">${escapeHtml(operator.display_name)}</option>`).join('')}</select></label>
          <label>GitHub login <input name="login" placeholder="octocat" required></label>
          <label>App kind <select name="app_kind"><option value="github_app">GitHub App</option><option value="oauth_app">OAuth App</option><option value="pat_reference">Personal token reference</option></select></label>
          <label>Credential reference <input name="credential_ref" placeholder="OS credential store key" required></label>
          <div class="form-actions" style="grid-column:1/-1"><button class="btn primary" type="submit">Register identity metadata</button></div>
        </form>
        <p class="hint-text" style="margin-top:8px">Identities hold separate stored sessions. The active identity is used when a repository does not pin one; a repository pinned to an identity always uses that identity. Tokens are write-only.</p>
        <div class="divider"></div>
        <h3 class="small">Authorize with GitHub</h3>
        <form data-form="device-start" class="inline-form">
          <label>Credential reference <input name="credential_ref" placeholder="github-identity-a" required></label>
          <button class="btn primary" type="submit">Start authorization</button>
        </form>
        <p class="hint-text" style="margin-top:8px">Uses the OAuth device flow with the client ID saved in Integration configuration; the token goes to the OS credential store, never to this page.</p>
      </div>
    </section>`;
}

/* -------------------------------------------------------------- search UI */

let searchTimer = null;

const COMMANDS = [
  { id: 'go-operations', title: 'Go to Operations', hint: 'Navigation' },
  { id: 'go-projects', title: 'Go to Projects', hint: 'Navigation' },
  { id: 'go-students', title: 'Go to Students', hint: 'Navigation' },
  { id: 'go-attention', title: 'Go to Attention queue', hint: 'Navigation' },
  { id: 'go-activity', title: 'Go to Activity', hint: 'Navigation' },
  { id: 'go-workspaces', title: 'Go to Workspaces', hint: 'Navigation' },
  { id: 'go-automations', title: 'Go to Automations', hint: 'Navigation' },
  { id: 'go-settings', title: 'Go to Settings', hint: 'Navigation' },
  { id: 'run-all-checks', title: 'Run all project checks', hint: 'Action' },
  { id: 'sync-now', title: 'Synchronize now (Cloudflare with Tailscale fallback)', hint: 'Action' },
  { id: 'backup-now', title: 'Create verified backup', hint: 'Action' },
  { id: 'sign-out', title: 'Sign out', hint: 'Session' },
];

function matchingCommands(query) {
  const needle = query.trim().toLowerCase();
  if (!needle) return [];
  return [...COMMANDS, ...identityCommands()]
    .filter((command) => `${command.title} ${command.hint}`.toLowerCase().includes(needle))
    .map((command) => ({
      entity_type: 'command',
      entity_id: command.id,
      title: command.title,
      snippet: command.hint,
      project_id: null,
    }));
}

function hideSearch() {
  $('#search-results').classList.add('hidden');
  $('#search-results').innerHTML = '';
}

function renderSearchResults(items) {
  state.searchItems = items;
  const container = $('#search-results');
  if (!items.length) {
    container.innerHTML = '<div class="search-empty">No matching records or commands.</div>';
  } else {
    container.innerHTML = items.map((item, index) => `
      <div class="search-hit" data-hit-index="${index}">
        <span class="hit-title">${escapeHtml(item.title)}</span>
        <span class="hit-meta">${item.entity_type === 'command' ? 'Command' : escapeHtml(humanize(item.entity_type))}${item.entity_id ? ` · ${escapeHtml(item.entity_id)}` : ''}${item.project_id ? ` · ${escapeHtml(item.project_id)}` : ''}</span>
        <span class="hit-snippet">${escapeHtml(item.snippet || '')}</span>
      </div>`).join('');
  }
  container.classList.remove('hidden');
}

async function runCommand(id) {
  switch (id) {
    case 'go-operations': location.hash = '#/operations'; break;
    case 'go-projects': location.hash = '#/projects'; break;
    case 'go-students': location.hash = '#/students'; break;
    case 'go-attention': location.hash = '#/attention'; break;
    case 'go-activity': location.hash = '#/activity'; break;
    case 'go-workspaces': location.hash = '#/workspaces'; break;
    case 'go-automations': location.hash = '#/automations'; break;
    case 'go-settings': location.hash = '#/settings'; break;
    case 'run-all-checks': {
      const report = await api('/checks/run-all', { method: 'POST' });
      toast(`Ran ${report.checks} checks across ${report.projects} projects`, 'success');
      render();
      break;
    }
    case 'sync-now': {
      const result = await api('/sync/now', { method: 'POST' });
      const report = result.report || {};
      toast(`Sync via ${humanize(result.transport)}${result.fallback_used ? ' (fallback)' : ''}: applied ${report.applied ?? report.received ?? 0}`, 'success');
      render();
      break;
    }
    case 'backup-now': {
      const report = await api('/backup', { method: 'POST' });
      toast(`Backup verified: ${report.path}`, 'success');
      break;
    }
    case 'sign-out':
      await api('/auth/logout', { method: 'POST' });
      updateSessionFooter(null);
      await showAuthScreen();
      break;
    default:
      if (id.startsWith('switch-identity:')) {
        const identityId = id.slice('switch-identity:'.length);
        await api(`/github/connections/${encodeURIComponent(identityId)}/activate`, { method: 'POST' });
        toast('GitHub identity switched', 'success');
        await loadGithubConnections();
        render();
        return;
      }
      toast(`Unknown command: ${id}`, 'error');
  }
}

async function openSearchHit(index) {
  const hit = (state.searchItems || [])[index];
  if (!hit) return;
  hideSearch();
  $('#global-search').value = '';
  if (hit.entity_type === 'command') {
    await runCommand(hit.entity_id);
    return;
  }
  if (hit.entity_type === 'activity') {
    if (hit.project_id) {
      state.projectTab = 'activity';
      location.hash = `#/project/${encodeURIComponent(hit.project_id)}`;
      render();
    } else {
      location.hash = '#/activity';
    }
    return;
  }
  if (hit.entity_type === 'project') location.hash = `#/project/${encodeURIComponent(hit.entity_id)}`;
  else if (hit.entity_type === 'requirement' || hit.entity_type === 'note' || hit.entity_type === 'repository' || hit.entity_type === 'workspace') {
    state.projectTab = hit.entity_type === 'requirement' ? 'requirements' : hit.entity_type === 'note' ? 'notes' : 'repositories';
    location.hash = `#/project/${encodeURIComponent(hit.project_id || hit.entity_id)}`;
    render();
  } else if (hit.entity_type === 'student') location.hash = '#/students';
  else if (hit.entity_type === 'action') location.hash = '#/attention';
  else if (['github_repository', 'github_branch', 'github_commit'].includes(hit.entity_type)) {
    state.projectTab = 'repository';
    location.hash = `#/project/${encodeURIComponent(hit.project_id)}`;
    render();
  } else if (hit.entity_type === 'github_pull') {
    state.projectTab = 'pulls';
    location.hash = `#/project/${encodeURIComponent(hit.project_id)}`;
    render();
  } else if (hit.entity_type === 'github_issue') {
    state.projectTab = 'issues';
    location.hash = `#/project/${encodeURIComponent(hit.project_id)}`;
    render();
  } else location.hash = '#/operations';
}

/* --------------------------------------------------------------- actions */

async function handleForm(form, submitter) {
  const name = form.dataset.form;
  const data = Object.fromEntries(new FormData(form).entries());
  const formData = new FormData(form);
  const project = form.dataset.project;
  const mode = submitter ? submitter.value : null;

  switch (name) {
    case 'create-student':
      await api('/students', {
        method: 'POST',
        body: JSON.stringify({
          id: data.id || undefined,
          display_name: data.display_name,
          alias: data.alias || undefined,
          contact_ref: data.contact_ref || undefined,
          intake_status: data.intake_status || undefined,
          notes: data.notes || undefined,
        }),
      });
      toast('Student created', 'success');
      form.reset();
      render();
      break;

    case 'import-student-csv': {
      const file = formData.get('csv_file');
      if (!(file instanceof File) || !file.size) throw new Error('Choose a non-empty CSV file');
      const preview = mode === 'preview';
      const result = await api(`/registry/intake.csv?dry_run=${preview}`, {
        method: 'POST',
        headers: { 'content-type': 'text/csv' },
        body: await file.text(),
      });
      const resultElement = $('[data-intake-result]', form);
      if (preview) {
        resultElement.textContent = `Preview: ${result.students_to_create} student(s), ${result.project_links_to_create} project link(s), ${result.github_candidates_to_record} unverified GitHub candidate(s). No changes were made. Choose Import students to apply.`;
        toast('CSV preview is ready', 'success');
      } else {
        resultElement.textContent = `Imported ${result.students_created} student(s) and ${result.project_links_created} project link(s). GitHub usernames remain unverified candidates.`;
        toast(`Imported ${result.students_created} student(s)`, 'success');
        form.reset();
        render();
      }
      break;
    }

    case 'create-project':
      await api('/projects', {
        method: 'POST',
        body: JSON.stringify({
          name: data.name,
          description: data.description || undefined,
          student_ids: formData.getAll('student_ids'),
          owner_id: data.owner_id || undefined,
          reviewer_id: data.reviewer_id || undefined,
          tech_stack: splitList(data.tech_stack),
        }),
      });
      toast('Project created', 'success');
      form.reset();
      render();
      break;

    case 'create-requirement':
      await api(`/projects/${encodeURIComponent(project)}/requirements`, {
        method: 'POST',
        body: JSON.stringify({
          id: data.id,
          title: data.title,
          description: data.description || undefined,
          priority: data.priority,
          prd_version: data.prd_version ? Number(data.prd_version) : undefined,
        }),
      });
      toast('Requirement added', 'success');
      form.reset();
      render();
      break;

    case 'verify-requirement':
      await api(`/projects/${encodeURIComponent(form.dataset.project)}/requirements/${encodeURIComponent(form.dataset.req)}/transition`, {
        method: 'POST',
        body: JSON.stringify({ status: 'verified', evidence: data.evidence, method: data.method }),
      });
      toast('Requirement verified with recorded evidence', 'success');
      closeModal();
      render();
      break;

    case 'add-note':
      await api(`/projects/${encodeURIComponent(project)}/notes`, {
        method: 'POST',
        body: JSON.stringify({
          inspected: data.inspected || undefined,
          found: data.found,
          action_taken: data.action_taken || undefined,
          unresolved: data.unresolved || undefined,
          next_step: data.next_step || undefined,
        }),
      });
      toast('Handoff note saved', 'success');
      form.reset();
      render();
      break;

    case 'link-repository':
      await api(`/projects/${encodeURIComponent(project)}/repositories`, {
        method: 'POST',
        body: JSON.stringify({
          owner: data.owner,
          name: data.name,
          url: data.url || undefined,
          default_branch: data.default_branch || undefined,
          identity_ref: data.identity_ref || undefined,
        }),
      });
      toast('Repository linked', 'success');
      form.reset();
      render();
      break;

    case 'update-workspace':
      await api(`/projects/${encodeURIComponent(project)}/workspace`, {
        method: 'PUT',
        body: JSON.stringify({
          local_path: data.local_path,
          remote: data.remote || undefined,
          active_branch: data.active_branch || undefined,
          git_identity_name: data.git_identity_name || undefined,
          git_identity_email: data.git_identity_email || undefined,
          dev_commands: splitList(data.dev_commands),
          env_refs: splitList(data.env_refs),
          toolchain_notes: data.toolchain_notes || undefined,
          state: data.state,
        }),
      });
      toast('Workspace saved (isolation validated)', 'success');
      render();
      break;

    case 'update-project':
      await api(`/projects/${encodeURIComponent(project)}`, {
        method: 'PATCH',
        body: JSON.stringify({
          name: data.name,
          description: data.description,
          status: data.status,
          owner_id: data.owner_id || undefined,
          reviewer_id: data.reviewer_id || undefined,
          tech_stack: splitList(data.tech_stack),
          notes: data.notes,
          archived: formData.get('archived') === 'on',
        }),
      });
      toast('Project updated', 'success');
      render();
      break;

    case 'import-prd':
      await api(`/projects/${encodeURIComponent(project)}/prd`, {
        method: 'POST',
        body: JSON.stringify({ content: data.content }),
      });
      toast('PRD version imported', 'success');
      form.reset();
      render();
      break;

    case 'import-parsed': {
      const ids = formData.getAll('ids');
      const result = await api(`/projects/${encodeURIComponent(project)}/prd/import`, {
        method: 'POST',
        body: JSON.stringify({ version: Number(form.dataset.version), ids }),
      });
      toast(`Imported ${result.imported} requirement(s), skipped ${result.skipped}`, 'success');
      closeModal();
      render();
      break;
    }

    case 'register-identity':
      await api('/identities', {
        method: 'POST',
        body: JSON.stringify({
          id: data.id,
          operator_id: data.operator_id,
          login: data.login,
          app_kind: data.app_kind,
          credential_ref: data.credential_ref,
        }),
      });
      toast('Identity metadata registered', 'success');
      form.reset();
      render();
      break;

    case 'sync-exchange':
      {
        const report = await api('/sync/exchange', {
          method: 'POST',
          body: JSON.stringify({ directory: data.directory, peer_name: data.peer_name }),
        });
        toast(`Sync: exported ${report.exported}, applied ${report.applied}, conflicts ${report.conflicts}`, 'success');
        render();
      }
      break;

    case 'git-checkout':
      await api(`/projects/${encodeURIComponent(project)}/git/checkout`, {
        method: 'POST',
        body: JSON.stringify({ branch: data.branch }),
      });
      toast(`Switched to ${data.branch}`, 'success');
      render();
      break;

    case 'git-create-branch':
      await api(`/projects/${encodeURIComponent(project)}/git/branch`, {
        method: 'POST',
        body: JSON.stringify({ name: data.name }),
      });
      toast(`Created branch ${data.name}`, 'success');
      render();
      break;

    case 'git-commit':
      await api(`/projects/${encodeURIComponent(project)}/git/commit`, {
        method: 'POST',
        body: JSON.stringify({ message: data.message }),
      });
      toast('Commit created with verified identity', 'success');
      render();
      break;

    case 'git-reset':
      if (formData.get('confirm') !== 'on') throw new Error('Tick the confirmation box before a hard reset');
      await api(`/projects/${encodeURIComponent(project)}/git/reset`, {
        method: 'POST',
        body: JSON.stringify({ target: data.target, reason: data.reason, confirm: true }),
      });
      toast('Repository hard reset', 'success');
      render();
      break;

    case 'grant-access':
      await api(`/projects/${encodeURIComponent(project)}/access/${encodeURIComponent(data.operator_id)}`, {
        method: 'PUT',
        body: JSON.stringify({ role: data.role }),
      });
      toast('Project access granted', 'success');
      render();
      break;

    case 'auth-login':
      await api('/auth/login', {
        method: 'POST',
        body: JSON.stringify({ operator_id: data.operator_id, password: data.password }),
      });
      toast('Signed in', 'success');
      await boot();
      break;

    case 'auth-setup':
      if (data.password !== data.confirm_password) throw new Error('Passwords do not match');
      await api('/auth/setup', {
        method: 'POST',
        body: JSON.stringify({
          operator_id: data.operator_id,
          display_name: data.display_name,
          password: data.password,
          confirm_password: data.confirm_password,
        }),
      });
      toast('Account ready', 'success');
      await boot();
      break;

    case 'operator-profile':
      await api('/auth/profile', {
        method: 'PUT',
        body: JSON.stringify({ display_name: data.display_name }),
      });
      toast('Your name was updated', 'success');
      await boot();
      break;

    case 'bulk-checks': {
      const projectIds = formData.getAll('project_ids');
      if (!projectIds.length) throw new Error('Select at least one project');
      if (mode === 'preview') {
        const preview = await api('/bulk/checks/preview', {
          method: 'POST',
          body: JSON.stringify({ project_ids: projectIds }),
        });
        const problems = preview.projects.reduce(
          (total, project) => total + (project.checks || []).filter((check) => ['fail', 'warning'].includes(check.result)).length,
          0,
        );
        openModal('Bulk check preview (dry run)', `
          <div class="stack">
            ${preview.projects.map((project) => `
              <section class="card flush">
                <div class="card-head"><h2>${escapeHtml(project.name)}</h2><span class="mono small">${escapeHtml(project.project_id)}</span></div>
                ${project.error ? `<div class="card-body"><p class="muted small">${escapeHtml(project.error)}</p></div>` : `<div class="table-wrap"><table>
                  <thead><tr><th>Check</th><th>Result</th><th>Evidence</th></tr></thead>
                  <tbody>${project.checks.map((check) => `<tr><td class="mono">${escapeHtml(check.check_id)}</td><td>${chip(check.result)}</td><td class="muted">${escapeHtml(check.evidence || check.error || '–')}</td></tr>`).join('')}</tbody>
                </table></div>`}
              </section>`).join('')}
            <p class="hint-text">Dry run: ${problems} result(s) would need attention. Nothing was written.</p>
            <div class="form-actions"><button class="btn primary" data-action="close-modal">Close</button></div>
          </div>`);
      } else {
        const created = await api('/bulk/runs', {
          method: 'POST',
          body: JSON.stringify({ project_ids: projectIds }),
        });
        const report = await api(`/bulk/runs/${encodeURIComponent(created.run.id)}/execute`, { method: 'POST' });
        toast(`Bulk run finished: ${report.succeeded} succeeded, ${report.failed} failed`, report.failed ? 'error' : 'success');
        await refreshNotificationBadge();
        render();
      }
      break;
    }

    case 'device-start': {
      const started = await api('/github/device/start', {
        method: 'POST',
        body: JSON.stringify({ credential_ref: data.credential_ref }),
      });
      startDevicePolling(data.credential_ref, started);
      break;
    }

    case 'integration-settings':
      await api('/integration-settings', {
        method: 'PUT',
        body: JSON.stringify({
          github_client_id: data.github_client_id,
          editor_command: data.editor_command,
          relay_url: data.relay_url,
          peer_sync_url: data.peer_sync_url,
          serve_host: data.serve_host,
          serve_port: data.serve_port,
        }),
      });
      toast('Integration configuration saved', 'success');
      render();
      break;

    case 'integration-secrets': {
      const keys = ['github_client_secret', 'relay_token', 'peer_sync_token', 'peer_accept_token'];
      let stored = 0;
      for (const key of keys) {
        if (data[key]) {
          await api('/integration-settings/secrets', {
            method: 'PUT',
            body: JSON.stringify({ key, value: data[key] }),
          });
          stored += 1;
        }
      }
      form.reset();
      toast(stored ? `${stored} secret(s) stored in the OS credential store` : 'No secrets entered', stored ? 'success' : '');
      render();
      break;
    }

    case 'broker-token': {
      await api('/broker/token', {
        method: 'PUT',
        body: JSON.stringify({ token: data.token }),
      });
      form.reset();
      toast('Broker token stored in the OS credential store', 'success');
      render();
      break;
    }

    case 'identity-token': {
      await api(`/identities/${encodeURIComponent(form.dataset.id)}/token`, {
        method: 'PUT',
        body: JSON.stringify({ token: data.token }),
      });
      toast('GitHub token stored and client activated', 'success');
      closeModal();
      render();
      break;
    }

    default:
      toast(`Unhandled form: ${name}`, 'error');
  }
}

function openVerifyModal(projectId, requirementId) {
  openModal('Verify requirement', `
    <form data-form="verify-requirement" data-project="${escapeHtml(projectId)}" data-req="${escapeHtml(requirementId)}" class="stack">
      <label>Evidence <textarea name="evidence" rows="4" required placeholder="What was run or reviewed, and what was the actual result?"></textarea></label>
      <label>Method
        <select name="method">
          <option value="manual_review">Manual review</option>
          <option value="test_execution">Test execution</option>
          <option value="deterministic_check">Deterministic check</option>
          <option value="external_evidence">External evidence</option>
        </select>
      </label>
      <p class="hint-text">A merged PR, a passing unrelated test, or an agent's completion claim never counts as verification. This records who verified the requirement, when, and with what evidence.</p>
      <div class="form-actions">
        <button type="button" class="btn" data-action="close-modal">Cancel</button>
        <button class="btn primary" type="submit">Record verification</button>
      </div>
    </form>`);
}

async function handleButton(button) {
  const action = button.dataset.action;
  const id = button.dataset.id;

  switch (action) {
    case 'close-modal':
      stopDevicePolling();
      closeModal();
      break;

    case 'ack-action':
    case 'resolve-action':
    case 'dismiss-action': {
      const status = action === 'ack-action' ? 'acknowledged' : action === 'resolve-action' ? 'resolved' : 'dismissed';
      await api(`/actions/${encodeURIComponent(id)}`, { method: 'PATCH', body: JSON.stringify({ status }) });
      toast(`Action ${status}`, 'success');
      render();
      break;
    }

    case 'transition-requirement': {
      const project = button.dataset.project;
      const requirement = button.dataset.req;
      const select = document.querySelector(`select[data-role="next-status"][data-req="${CSS.escape(requirement)}"]`);
      const status = select ? select.value : null;
      if (!status) return;
      if (status === 'verified') {
        openVerifyModal(project, requirement);
        return;
      }
      await api(`/projects/${encodeURIComponent(project)}/requirements/${encodeURIComponent(requirement)}/transition`, {
        method: 'POST',
        body: JSON.stringify({ status }),
      });
      toast(`Requirement moved to ${humanize(status)}`, 'success');
      render();
      break;
    }

    case 'backup': {
      button.disabled = true;
      try {
        const report = await api('/backup', { method: 'POST' });
        toast(`Backup verified: ${report.path}`, 'success');
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'diagnostics': {
      const result = await api('/diagnostics');
      openModal('Diagnostics', `<pre>${escapeHtml(result.markdown)}</pre>`);
      break;
    }

    case 'resolve-conflict': {
      await api(`/sync/conflicts/${encodeURIComponent(id)}/resolve`, {
        method: 'POST',
        body: JSON.stringify({ resolution: button.dataset.resolution }),
      });
      toast('Conflict resolved', 'success');
      render();
      break;
    }

    case 'run-checks': {
      const project = button.dataset.project;
      button.disabled = true;
      try {
        const summary = await api(`/projects/${encodeURIComponent(project)}/checks/run`, { method: 'POST' });
        toast(`Checks: ${summary.passed} passed, ${summary.failed} failed, ${summary.warnings} warnings, ${summary.skipped} skipped`, summary.failed ? 'error' : 'success');
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'run-all-checks': {
      button.disabled = true;
      try {
        const report = await api('/checks/run-all', { method: 'POST' });
        toast(`Ran ${report.checks} checks across ${report.projects} projects: ${report.failures} failures, ${report.warnings} warnings`, report.failures ? 'error' : 'success');
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'git-stage':
      await api(`/projects/${encodeURIComponent(button.dataset.project)}/git/stage`, { method: 'POST' });
      toast('All changes staged', 'success');
      render();
      break;

    case 'git-clone':
    case 'git-fetch':
    case 'git-pull': {
      const operation = button.dataset.action.slice(4);
      const messages = {
        clone: 'Cloned the linked repository',
        fetch: 'Fetched the verified remote',
        pull: 'Pulled from the verified remote',
      };
      button.disabled = true;
      try {
        await api(`/projects/${encodeURIComponent(button.dataset.project)}/git/${operation}`, { method: 'POST' });
        toast(messages[operation], 'success');
        await render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'git-push':
      await api(`/projects/${encodeURIComponent(button.dataset.project)}/git/push`, { method: 'POST' });
      toast('Pushed to the verified remote', 'success');
      break;

    case 'git-diff': {
      const diff = await api(`/projects/${encodeURIComponent(button.dataset.project)}/git/diff`);
      const panel = $('#git-diff');
      if (panel) {
        panel.classList.remove('hidden');
        panel.innerHTML = `<pre>${escapeHtml(diff.stat || '(no unstaged diff)')}\n\n--- recent commits ---\n${escapeHtml(diff.log || '')}</pre>`;
      }
      break;
    }

    case 'view-pull':
      await openPullRequest(button.dataset.project, Number(button.dataset.number));
      break;

    case 'view-commit':
      await openCommit(button.dataset.project, button.dataset.sha);
      break;

    case 'parse-prd': {
      const parsed = await api(`/projects/${encodeURIComponent(button.dataset.project)}/prd/parse`, {
        method: 'POST',
        body: JSON.stringify({}),
      });
      if (!parsed.candidates.length) {
        toast('No requirement candidates found in the PRD', '');
        break;
      }
      openModal(`PRD v${parsed.version} requirement candidates`, `
        <form data-form="import-parsed" data-project="${escapeHtml(button.dataset.project)}" data-version="${parsed.version}">
          <p class="hint-text">${parsed.candidates.length} candidate(s) found deterministically. Existing IDs are disabled.</p>
          <div class="table-wrap"><table>
            <thead><tr><th></th><th>ID</th><th>Title</th><th>Priority</th></tr></thead>
            <tbody>${parsed.candidates.map((candidate) => {
              const exists = parsed.existing_ids.includes(candidate.id);
              return `<tr>
                <td><input type="checkbox" name="ids" value="${escapeHtml(candidate.id)}" ${exists ? 'disabled' : 'checked'}></td>
                <td class="mono">${escapeHtml(candidate.id)}</td>
                <td>${escapeHtml(candidate.title)}</td>
                <td><span class="chip neutral no-dot">${escapeHtml(candidate.priority)}</span></td>
              </tr>`;
            }).join('')}</tbody>
          </table></div>
          <div class="form-actions">
            <button type="button" class="btn" data-action="close-modal">Cancel</button>
            <button class="btn primary" type="submit">Import selected</button>
          </div>
        </form>`);
      break;
    }

    case 'new-terminal': {
      const projectId = button.dataset.project;
      const session = await api(`/projects/${encodeURIComponent(projectId)}/terminal`, {
        method: 'POST',
        body: JSON.stringify({ label: null }),
      });
      toast('Terminal session started', 'success');
      await loadTerminals(projectId);
      attachTerminal(projectId, session);
      break;
    }

    case 'attach-terminal': {
      const session = (state.terminals || []).find((item) => item.id === button.dataset.id);
      if (session) attachTerminal(button.dataset.project, session);
      break;
    }

    case 'stop-terminal': {
      await api(`/terminal/${encodeURIComponent(button.dataset.id)}`, { method: 'DELETE' });
      if (state.terminal && state.terminal.sessionId === button.dataset.id) {
        disposeTerminal();
        const card = $('#terminal-card');
        if (card) card.style.display = 'none';
      }
      toast('Terminal stopped', 'success');
      await loadTerminals(button.dataset.project);
      break;
    }

    case 'close-terminal': {
      disposeTerminal();
      const card = $('#terminal-card');
      if (card) card.style.display = 'none';
      break;
    }

    case 'reinspect-identity': {
      const identity = await api(`/identities/${encodeURIComponent(id)}/reinspect`, { method: 'POST' });
      toast(`Permissions re-inspected: ${(identity.permissions?.scopes || []).join(', ') || 'no scopes reported'}`, 'success');
      render();
      break;
    }

    case 'set-identity-token': {
      openModal('Store GitHub token', `
        <form data-form="identity-token" data-id="${escapeHtml(id)}" class="stack">
          <label>Token <input type="password" name="token" autocomplete="off" required placeholder="ghp_… or gho_…"></label>
          <p class="hint-text">The token is sent to the local cockpit server and stored in the OS credential store. It is never displayed again, logged, or written to the database.</p>
          <div class="form-actions">
            <button type="button" class="btn" data-action="close-modal">Cancel</button>
            <button class="btn primary" type="submit">Store token</button>
          </div>
        </form>`);
      break;
    }

    case 'generate-peer-token': {
      const generated = await api('/sync/token', { method: 'POST' });
      await render();
      openModal('Peer accept token', `
        <div class="stack">
          <p>Configure this token on the other machine as its peer sync token. It is shown only once.</p>
          <pre>${escapeHtml(generated.token)}</pre>
          <div class="form-actions"><button class="btn primary" data-action="close-modal">Done</button></div>
        </div>`);
      break;
    }

    case 'clear-secret': {
      await api(`/integration-settings/secrets/${encodeURIComponent(button.dataset.key)}`, { method: 'DELETE' });
      toast('Secret cleared', 'success');
      render();
      break;
    }

    case 'run-http-sync': {
      button.disabled = true;
      try {
        const report = await api('/sync/http/run', { method: 'POST' });
        toast(`Peer sync: sent ${report.sent}, received ${report.received}, applied ${report.applied}`, 'success');
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'run-relay-sync': {
      button.disabled = true;
      try {
        const report = await api('/sync/relay/run', { method: 'POST' });
        toast(`Relay sync: sent ${report.sent}, applied ${report.applied}`, 'success');
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'sync-now': {
      button.disabled = true;
      try {
        const result = await api('/sync/now', { method: 'POST' });
        const report = result.report || {};
        toast(`Sync via ${humanize(result.transport)}${result.fallback_used ? ' (fallback)' : ''}: applied ${report.applied ?? report.received ?? 0}`, 'success');
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'activate-identity': {
      await api(`/github/connections/${encodeURIComponent(id)}/activate`, { method: 'POST' });
      toast('Active GitHub identity switched', 'success');
      await loadGithubConnections();
      render();
      break;
    }

    case 'reload-github-connections': {
      const result = await api('/github/connections/reload', { method: 'POST' });
      toast(`Reloaded ${result.connected.length} GitHub session(s)`, 'success');
      await loadGithubConnections();
      render();
      break;
    }

    case 'save-repo-identity': {
      const select = document.querySelector(`select[data-role="repo-identity"][data-repo="${CSS.escape(button.dataset.repo)}"]`);
      const identityId = select && select.value ? select.value : null;
      await api(`/projects/${encodeURIComponent(button.dataset.project)}/repositories/${encodeURIComponent(button.dataset.repo)}/identity`, {
        method: 'POST',
        body: JSON.stringify({ identity_id: identityId }),
      });
      toast(identityId ? 'Repository pinned to identity' : 'Repository unpinned (uses active identity)', 'success');
      render();
      break;
    }

    case 'open-notifications':
      await openNotifications();
      break;

    case 'read-notification':
      await api(`/notifications/${encodeURIComponent(id)}/read`, { method: 'POST' });
      await refreshNotificationBadge();
      await openNotifications();
      break;

    case 'read-all-notifications':
      await api('/notifications/read-all', { method: 'POST' });
      await refreshNotificationBadge();
      await openNotifications();
      break;

    case 'execute-bulk-run': {
      button.disabled = true;
      try {
        const report = await api(`/bulk/runs/${encodeURIComponent(id)}/execute`, { method: 'POST' });
        toast(`Bulk run finished: ${report.succeeded} succeeded, ${report.failed} failed`, report.failed ? 'error' : 'success');
        await refreshNotificationBadge();
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'cancel-bulk-run':
      await api(`/bulk/runs/${encodeURIComponent(id)}/cancel`, { method: 'POST' });
      toast('Bulk run cancelled', 'success');
      render();
      break;

    case 'retry-bulk-run': {
      const result = await api(`/bulk/runs/${encodeURIComponent(id)}/retry`, { method: 'POST' });
      toast(`Requeued ${result.retried} item(s)`, 'success');
      render();
      break;
    }

    case 'approve-agent-approval':
    case 'deny-agent-approval': {
      const approve = action === 'approve-agent-approval';
      await api(`/agent/approvals/${encodeURIComponent(id)}/decision`, {
        method: 'POST',
        body: JSON.stringify({ approve }),
      });
      toast(approve ? 'Approval granted' : 'Approval denied', 'success');
      render();
      break;
    }

    case 'end-agent-session':
      await api(`/agent/sessions/${encodeURIComponent(id)}/end`, { method: 'POST' });
      toast('Agent session ended', 'success');
      render();
      break;

    case 'inspect-agent-session': {
      const detail = await api(`/agent/sessions/${encodeURIComponent(id)}`);
      openModal(`Agent session ${detail.session.id}`, `
        <div class="stack">
          <div class="context-strip" style="margin-top:0">
            <span>Agent <strong>${escapeHtml(detail.session.agent_name)}</strong></span>
            <span>Project <strong>${escapeHtml(detail.session.project_id)}</strong></span>
            <span>Status <strong>${escapeHtml(detail.session.status)}</strong></span>
          </div>
          ${detail.calls.length ? `<div class="table-wrap"><table>
            <thead><tr><th>Tool</th><th>Status</th><th>Result</th><th>When</th></tr></thead>
            <tbody>${detail.calls.map((call) => `<tr>
              <td class="mono">${escapeHtml(call.tool_name)}</td>
              <td>${chip(call.status)}</td>
              <td class="muted small">${escapeHtml(call.result_summary)}</td>
              <td class="faint">${relTime(call.created_at)}</td>
            </tr>`).join('')}</tbody>
          </table></div>` : emptyState('No tool calls recorded')}
          <div class="form-actions"><button class="btn primary" data-action="close-modal">Close</button></div>
        </div>`);
      break;
    }

    case 'queue-github-refresh': {
      const job = await api(`/projects/${encodeURIComponent(button.dataset.project)}/github/refresh`, { method: 'POST' });
      toast(`Repository refresh queued (${job.id})`, 'success');
      break;
    }

    case 'drain-github-jobs': {
      button.disabled = true;
      try {
        const report = await api('/github/jobs/drain', { method: 'POST' });
        toast(`Processed ${report.processed} GitHub job(s)`, 'success');
        render();
      } finally {
        button.disabled = false;
      }
      break;
    }

    case 'cancel-github-job': {
      await api(`/github/jobs/${encodeURIComponent(id)}/cancel`, { method: 'POST' });
      toast('GitHub job cancelled', 'success');
      render();
      break;
    }

    case 'open-workspace': {
      const opened = await api(`/projects/${encodeURIComponent(button.dataset.project)}/open`, {
        method: 'POST',
        body: JSON.stringify({ target: button.dataset.target }),
      });
      toast(`Opened ${opened.path}`, 'success');
      break;
    }

    case 'restore-workspace': {
      const restored = await api(`/projects/${encodeURIComponent(button.dataset.project)}/workspace/restore`, { method: 'POST' });
      toast(`Workspace restored on ${restored.repo.branch || 'detached HEAD'}`, 'success');
      render();
      break;
    }

    case 'revoke-access': {
      await api(`/projects/${encodeURIComponent(button.dataset.project)}/access/${encodeURIComponent(button.dataset.operator)}`, { method: 'DELETE' });
      toast('Project access revoked', 'success');
      render();
      break;
    }

    case 'browser-open': {
      await api(`/students/${encodeURIComponent(button.dataset.id)}/browser-profile/open`, { method: 'POST' });
      toast('GitHub window opened; sign in manually in that window', 'success');
      render();
      break;
    }

    case 'browser-confirm': {
      await api(`/students/${encodeURIComponent(button.dataset.id)}/browser-profile/session`, {
        method: 'POST',
        body: JSON.stringify({ state: button.dataset.state }),
      });
      toast('Operator session state recorded (no profile data read)', 'success');
      render();
      break;
    }

    case 'browser-reset': {
      await api(`/students/${encodeURIComponent(button.dataset.id)}/browser-profile/reset`, { method: 'POST' });
      toast('Local browser profile reset', 'success');
      render();
      break;
    }

    case 'clear-broker-token': {
      await api('/broker/token', { method: 'DELETE' });
      toast('Broker token removed from the credential store', 'success');
      render();
      break;
    }

    case 'logout':
      await api('/auth/logout', { method: 'POST' });
      updateSessionFooter(null);
      await showAuthScreen();
      break;

    default:
      toast(`Unhandled action: ${action}`, 'error');
  }
}

/* ------------------------------------------------------------ global wiring */

document.addEventListener('click', (event) => {
  if (event.target.classList && event.target.classList.contains('modal-backdrop')) {
    closeModal();
    return;
  }
  const tab = event.target.closest('[data-tab]');
  if (tab) {
    state.projectTab = tab.dataset.tab;
    renderProjectTab();
    return;
  }
  const hit = event.target.closest('[data-hit-index]');
  if (hit) {
    openSearchHit(Number(hit.dataset.hitIndex)).catch((error) => toast(error.message, 'error'));
    return;
  }
  const button = event.target.closest('button[data-action]');
  if (button) {
    event.preventDefault();
    handleButton(button).catch((error) => toast(error.message, 'error'));
  }
});

document.addEventListener('submit', (event) => {
  const form = event.target.closest('form[data-form]');
  if (!form) return;
  event.preventDefault();
  handleForm(form, event.submitter).catch((error) => toast(error.message, 'error'));
});

$('#refresh-btn').addEventListener('click', () => render());

document.addEventListener('change', async (event) => {
  if (event.target.id === 'auth-operator') {
    state.authOperator = event.target.value;
    if (state.authStatus) renderAuthScreen(state.authStatus);
  }
  if (event.target.id === 'github-identity-select') {
    try {
      await api(`/github/connections/${encodeURIComponent(event.target.value)}/activate`, { method: 'POST' });
      toast('GitHub identity switched', 'success');
      await loadGithubConnections();
      render();
    } catch (error) {
      toast(error.message, 'error');
    }
  }
});

$('#global-search').addEventListener('input', (event) => {
  clearTimeout(searchTimer);
  const query = event.target.value.trim();
  if (!query) { hideSearch(); return; }
  searchTimer = setTimeout(async () => {
    const commands = matchingCommands(query);
    let hits = [];
    try {
      hits = await api(`/search?q=${encodeURIComponent(query)}`);
    } catch (error) {
      // Keep commands available even if the search endpoint fails.
    }
    renderSearchResults([...commands, ...hits]);
  }, 180);
});

$('#global-search').addEventListener('keydown', (event) => {
  if (event.key === 'Escape') hideSearch();
});

document.addEventListener('keydown', (event) => {
  const tag = document.activeElement ? document.activeElement.tagName : '';
  if (event.key === '/' && !['INPUT', 'TEXTAREA', 'SELECT'].includes(tag)) {
    event.preventDefault();
    $('#global-search').focus();
  }
  if (event.key === 'Escape') hideSearch();
});

/* --------------------------------------------------------------- bootstrap */

document.addEventListener('click', (event) => {
  if (!event.target.closest('.search-wrap')) hideSearch();
});

boot();

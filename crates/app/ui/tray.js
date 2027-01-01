'use strict';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const actions = [...document.querySelectorAll('button[data-action]')];
const status = document.getElementById('tray-status');
let busy = false;
let recentSite = '';

function syncPreferences() {
  const theme = readPreference('theme');
  preferences.language = preferredLanguage();
  preferences.theme = themes.includes(theme) ? theme : 'system';
  document.documentElement.lang = preferences.language;
  applyTheme();
  translateStaticUi();
  try {
    const recent = JSON.parse(readPreference('site-list'))?.recent ?? {};
    recentSite = Object.entries(recent).sort((a, b) => b[1] - a[1])[0]?.[0] ?? '';
  } catch { recentSite = ''; }
  document.querySelector('[data-action="recent"]').hidden = !recentSite;
  document.getElementById('tray-recent-name').textContent = recentSite;
}

async function syncUpdate() {
  const { phase, version } = await invoke('update_status').catch(() => ({}));
  const show = Boolean(version) && phase !== 'installing';
  document.querySelector('[data-action="update"]').hidden = !show;
  document.getElementById('tray-update-name').textContent = show ? t('update_available', { version }) : '';
}

function setStatus(text, error = false) {
  status.textContent = text;
  status.title = text;
  status.classList.toggle('error', error);
}

function dismiss() {
  invoke('tray_hide').catch(() => {});
}

document.addEventListener('contextmenu', (event) => event.preventDefault());

document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') {
    event.preventDefault();
    dismiss();
    return;
  }
  const enabled = actions.filter(button => !button.disabled && !button.hidden);
  if (!enabled.length) return;
  const index = enabled.indexOf(document.activeElement);
  const targets = {
    ArrowDown: (index + 1) % enabled.length,
    ArrowUp: (index < 1 ? enabled.length : index) - 1,
    Home: 0,
    End: enabled.length - 1,
  };
  if (Object.hasOwn(targets, event.key)) {
    event.preventDefault();
    enabled[targets[event.key]].focus();
  }
});

async function runBulkAction(action) {
  const { busy: taskRunning, services } = await invoke('overview');
  if (taskRunning) throw 'busy';
  const targets = bulkTargets(services, action);
  if (!targets.length) throw 'bulk_none';
  const outcomes = await runBulkServices(targets, action, invoke);
  return { failed: outcomes.filter(({ status }) => status === 'failed').map(({ name }) => name) };
}

for (const button of actions) {
  button.addEventListener('click', async () => {
    if (busy) return;
    const id = button.dataset.action === 'recent' ? 'recent:' + recentSite : button.dataset.action;
    const serviceAction = ['start', 'restart', 'stop', 'stop_exit'].includes(id);
    busy = true;
    for (const item of actions) item.disabled = true;
    if (serviceAction) setStatus(t('working'));
    try {
      const result = ['start', 'restart', 'stop'].includes(id) ? await runBulkAction(id) : await invoke('tray_action', { id });
      if (result.failed.length) {
        setStatus(t('tray_failed', { services: result.failed.join(', ') }), true);
      } else if (serviceAction) {
        setStatus(t('done'));
      }
    } catch (error) {
      setStatus(t(error === 'busy' ? 'tray_busy' : String(error)), true);
    } finally {
      busy = false;
      for (const item of actions) item.disabled = false;
      if (document.hasFocus()) button.focus({ preventScroll: true });
    }
  });
}

syncPreferences();
syncUpdate();
window.addEventListener('storage', syncPreferences);
listen('update:changed', syncUpdate);
listen('tray:opened', () => {
  syncPreferences();
  syncUpdate();
  if (!busy) {
    if (!status.classList.contains('error')) setStatus('');
    document.querySelector('[data-action="open"]').focus({ preventScroll: true });
  }
});

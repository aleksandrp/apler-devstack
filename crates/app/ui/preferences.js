'use strict';

const languages = {
  en: 'English',
  de: 'Deutsch',
  es: 'Español',
  fr: 'Français',
  ru: 'Русский',
  fi: 'Suomi',
  sv: 'Svenska',
  nb: 'Norsk (bokmål)',
  et: 'Eesti',
  lv: 'Latviešu',
  lt: 'Lietuvių',
  pl: 'Polski',
};

const themes = ['system', 'light', 'dark'];
const systemTheme = matchMedia('(prefers-color-scheme: dark)');

function readPreference(key) {
  try {
    return localStorage.getItem('devstack.' + key);
  } catch {
    return null;
  }
}

function preferredLanguage() {
  const saved = readPreference('language');
  if (Object.hasOwn(languages, saved)) return saved;

  const locale = globalThis.devstackSystemLanguage || navigator.language;
  const language = locale?.toLowerCase().split('-')[0];
  const supported = language === 'no' ? 'nb' : language;
  return Object.hasOwn(languages, supported) ? supported : 'en';
}
const savedTheme = readPreference('theme');
const preferences = {
  language: preferredLanguage(),
  theme: themes.includes(savedTheme) ? savedTheme : 'system',
};

function applyTheme() {
  document.documentElement.dataset.theme = preferences.theme === 'system'
    ? (systemTheme.matches ? 'dark' : 'light')
    : preferences.theme;
}

function setPreference(key, value) {
  preferences[key] = value;
  try {
    localStorage.setItem('devstack.' + key, value);
  } catch {
    // The selected preference still applies if storage is unavailable.
  }
  if (key === 'theme') applyTheme();
  else document.documentElement.lang = value;
}

applyTheme();
document.documentElement.lang = preferences.language;
systemTheme.addEventListener('change', applyTheme);

// Services that take part in "start / restart / stop all", in the window and in the tray.
function bulkPreferences() {
  try { return JSON.parse(readPreference('bulk-services')) ?? {}; } catch { return {}; }
}
function inBulk(service) {
  const saved = bulkPreferences();
  return Object.hasOwn(saved, service.name) ? saved[service.name]
    : /^(apache|mariadb|mysql|postgres\d*|php|redis$|mailpit$)/.test(service.name);
}
function setBulk(name, value) {
  try { localStorage.setItem('devstack.bulk-services', JSON.stringify({ ...bulkPreferences(), [name]: value })); } catch {}
}
function bulkTargets(services, action) {
  // Apache starts after the services it depends on and stops before them.
  const apacheOrder = service => (service.name === 'apache') === (action !== 'stop') ? 1 : 0;
  return services.filter(service => service.exe_ok && inBulk(service))
    .sort((a, b) => apacheOrder(a) - apacheOrder(b));
}
async function runBulkServices(targets, action, invoke) {
  const outcomes = [];
  for (const service of targets) {
    if (action === 'restart' && !service.running) continue;
    try { outcomes.push(await invoke('service_action', { name: service.name, action })); }
    catch { outcomes.push({ name: service.label || service.name, status: 'failed' }); }
  }
  return outcomes.flat();
}

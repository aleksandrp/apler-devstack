function signIn({ origin, paths, recipe, login }) {
  const isLoginPage = () => window.top === window
    && location.origin === origin
    && paths.includes(location.pathname.replace(/\/+$/, ''));
  const fields = {
    wordpress: ['log', 'pwd'],
    drupal: ['name', 'pass'],
    django: ['username', 'password'],
    wagtail: ['username', 'password'],
    grav: ['username', 'password'],
    opencart: ['username', 'password'],
    prestashop: ['email', 'passwd'],
    sylius: ['_username', '_password'],
    payload: ['email', 'password'],
  };
  const [username, password] = fields[recipe];
  const find = (form, name, type) => [...form.querySelectorAll('input')]
    .find((input) => input.type !== 'hidden' && !input.disabled && input.getClientRects().length
      && (input.name === name || input.name.endsWith('[' + name + ']') || input.type === type));

  function fill(field, value) {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
    field.dispatchEvent(new Event('change', { bubbles: true }));
  }

  let attempts = 0;
  function submit() {
    if (!isLoginPage()) return;
    for (const form of document.forms) {
      if (recipe === 'payload' && form.dataset.formReady !== 'true') continue;
      const user = find(form, username, 'email');
      const pass = find(form, password, 'password');
      const button = form.querySelector('button[type="submit"]:not(:disabled), input[type="submit"]:not(:disabled)');
      if (!user || !pass || user === pass || !button) continue;

      const target = button.getAttribute('formtarget') || form.getAttribute('target') || '_self';
      const action = new URL(button.getAttribute('formaction') || form.getAttribute('action') || location.href, location.href);
      const method = (button.getAttribute('formmethod') || form.method).toLowerCase();
      if (target !== '_self' || action.origin !== origin || (method !== 'post' && recipe !== 'payload')) continue;
      if (method !== 'post') {
        // Payload handles submission in React. Block a native GET fallback before navigation.
        window.addEventListener('submit', (event) => {
          if (event.target === form) event.preventDefault();
        }, { once: true });
      }
      fill(user, login.username);
      fill(pass, login.password);
      if (recipe === 'payload') {
        setTimeout(() => {
          if (isLoginPage() && form.isConnected) form.requestSubmit(button);
        }, 0);
      } else {
        form.requestSubmit(button);
      }
      return;
    }
    if (++attempts < 24) setTimeout(submit, 250);
  }
  // Client-rendered login pages can appear before their handlers attach.
  setTimeout(submit, 300);
}

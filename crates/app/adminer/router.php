<?php
declare(strict_types=1);

$address = getenv('DEVSTACK_ADMINER_ADDRESS');
$devstackToken = getenv('DEVSTACK_ADMINER_TOKEN');
$base = '/' . $devstackToken . '/';
$path = explode('?', $_SERVER['REQUEST_URI'], 2)[0];
$fetchSite = $_SERVER['HTTP_SEC_FETCH_SITE'] ?? '';
if (
    $_SERVER['REMOTE_ADDR'] !== '127.0.0.1'
    || ($_SERVER['HTTP_HOST'] ?? '') !== $address
    || !in_array($fetchSite, ['', 'none', 'same-origin'], true)
    || !in_array($path, [$base, $base . 'theme.css', $base . 'ready'], true)
) {
    http_response_code(404);
    return;
}

header('Referrer-Policy: no-referrer');
header('X-Content-Type-Options: nosniff');
if ($path === $base . 'ready') {
    echo 'devstack-adminer-ready';
    return;
}
if ($path === $base . 'theme.css') {
    header('Content-Type: text/css; charset=utf-8');
    header('Cache-Control: no-cache');
    readfile(__DIR__ . '/theme.css');
    return;
}

unset($_SERVER['HTTP_X_FORWARDED_PREFIX']);
$devstackConfig = json_decode(file_get_contents(__DIR__ . '/settings.json'), true) ?? [];
$devstackTheme = $devstackConfig['theme'] ?? 'system';
// Use the app language when Adminer has no explicit language preference.
$_SERVER['HTTP_ACCEPT_LANGUAGE'] = $devstackConfig['language'] ?? 'en';
$devstackSqlite = isset($_GET['sqlite']);
if ($devstackSqlite) {
    $databases = $devstackConfig['sqlite'] ?? [];
    $database = $_GET['db'] ?? '';
    if ($_GET['sqlite'] !== '' || !$databases || ($database !== '' && !in_array($database, $databases, true))) {
        http_response_code(404);
        return;
    }
    if (($_GET['username'] ?? '') !== 'devstack') {
        header('Location: ' . $base . '?sqlite=&username=devstack');
        return;
    }
    require __DIR__ . '/sqlite-readability.php';
}

function adminer_object() {
    global $devstackSqlite, $devstackToken;
    if ($devstackSqlite) {
        \Adminer\set_password('sqlite', '', 'devstack', $devstackToken);
    }

    return new class extends \Adminer\Adminer {
        function login($login, $password) {
            global $devstackSqlite, $devstackToken, $devstackConfig;
            if ($devstackSqlite && \Adminer\DRIVER === 'sqlite') {
                return $login === 'devstack' && hash_equals($devstackToken, $password);
            }
            if ($password === '' && in_array(
                [\Adminer\DRIVER, \Adminer\SERVER, $login],
                $devstackConfig['local_without_password'] ?? [],
                true
            )) {
                return true;
            }
            return parent::login($login, $password);
        }

        function databases($flush = true): array {
            global $devstackSqlite, $devstackConfig;
            return $devstackSqlite ? $devstackConfig['sqlite'] : parent::databases($flush);
        }

        function loginForm(): void {
            $user = $_GET['devstack_user'] ?? null;
            if (is_string($user)) {
                $_GET['username'] ??= $user;
            }
            parent::loginForm();
        }

        function permanentLogin($create = false): string {
            return '';
        }

        function head($dark = null): bool {
            global $devstackSqlite;
            if ($devstackSqlite) {
                echo \Adminer\script(<<<'JS'
document.addEventListener('DOMContentLoaded', () => {
    const path = new URLSearchParams(location.search).get('db');
    const fileName = value => value.split('/').pop();

    if (path) {
        document.title = document.title.replace(path, fileName(path));
        for (const element of document.querySelectorAll('#breadcrumb, #breadcrumb a, #content h2')) {
            for (const node of element.childNodes) {
                if (node.nodeType === Node.TEXT_NODE && node.nodeValue.includes(path)) {
                    node.nodeValue = node.nodeValue.replace(path, fileName(path));
                    element.title = path;
                }
            }
        }
    }

    for (const option of document.querySelectorAll('#dbs select[name=db] option')) {
        if (!option.value) continue;
        option.title = option.value;
        option.textContent = fileName(option.value);
    }
});
JS);
            }
            return parent::head($dark);
        }

        function headers(): void {
            header('Referrer-Policy: no-referrer');
        }

        function bodyClass(): void {
            global $devstackTheme;
            parent::bodyClass();
            echo ' devstack-' . $devstackTheme;
        }

        function css(): array {
            global $devstackTheme;
            return ['theme.css' => $devstackTheme === 'system' ? '' : $devstackTheme];
        }
    };
}

require __DIR__ . '/adminer.php';


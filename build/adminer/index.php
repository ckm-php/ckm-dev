<?php
/**
 * CK Dev's entry to Adminer, and the only PHP file the web server may run
 * (build/adminer/README.md). It lets Adminer reach CK Dev's own PostgreSQL
 * and Redis (Valkey) on 127.0.0.1 and nothing else, then runs upstream's
 * adminer/index.php unchanged.
 *
 * Settings arrive as FastCGI parameters: CK_ADMINER_PG_PORT,
 * CK_ADMINER_PG_PASSWORD ("on" or "off") and CK_ADMINER_REDIS_PORT. A
 * database whose parameters are missing or malformed is not offered.
 *
 * PostgreSQL is always reached over TCP: CK Dev's pg_hba.conf trusts
 * 127.0.0.1 while no password is set and asks for it once one is, so the
 * private socket is never needed.
 *
 * Needs PHP 8.0 or newer, as upstream does.
 */

const CK_ADMINER_HOST = '127.0.0.1';

/** Answers 403 with a plain reason and stops. */
function ck_adminer_refuse(string $why): void
{
    http_response_code(403);
    header('Content-Type: text/plain; charset=utf-8');
    echo "CK Dev's Adminer: $why\n";
    exit;
}

/** The port in a FastCGI parameter, or null when it is not 1024 to 65535. */
function ck_adminer_port(string $name): ?int
{
    $value = $_SERVER[$name] ?? null;
    if (!is_string($value) || !preg_match('~^[1-9][0-9]{3,4}$~D', $value)) {
        return null;
    }
    $port = (int) $value;
    return $port >= 1024 && $port <= 65535 ? $port : null;
}

/** Whether CK Dev's PostgreSQL asks for a password on 127.0.0.1. */
function ck_adminer_pg_password(): bool
{
    return ($_SERVER['CK_ADMINER_PG_PASSWORD'] ?? null) === 'on';
}

/** [Adminer driver id => "127.0.0.1:<port>"] for the databases offered. */
function ck_adminer_servers(): array
{
    $servers = [];
    $pg = ck_adminer_port('CK_ADMINER_PG_PORT');
    $mode = $_SERVER['CK_ADMINER_PG_PASSWORD'] ?? null;
    if ($pg !== null && ($mode === 'on' || $mode === 'off')) {
        $servers['pgsql'] = CK_ADMINER_HOST . ":$pg";
    }
    $redis = ck_adminer_port('CK_ADMINER_REDIS_PORT');
    if ($redis !== null) {
        $servers['redis'] = CK_ADMINER_HOST . ":$redis";
    }
    return $servers;
}

/** The fixed server of the request's driver; refuses any other driver. */
function ck_adminer_server(): string
{
    $servers = ck_adminer_servers();
    if (!defined('Adminer\DRIVER') || !isset($servers[\Adminer\DRIVER])) {
        ck_adminer_refuse('only PostgreSQL and Redis are offered');
    }
    return $servers[\Adminer\DRIVER];
}

// With filter.default set, bootstrap.inc.php rebuilds $_GET, $_POST and
// $_COOKIE from the raw request, which would undo the checks below.
if (!preg_match('~^(unsafe_raw)?$~D', (string) ini_get('filter.default')) || ini_get('filter.default_flags')) {
    ck_adminer_refuse('PHP\'s filter.default must be off');
}
// Only the compiled Adminer serves ?file=; the source tree has no
// compile_file() for it.
if (isset($_GET['file'])) {
    ck_adminer_refuse('not found');
}

// Adminer takes its driver from the first of these query keys that is set,
// and falls back to MySQL ("server"), which cannot be taken out of its list.
// The keys are the drivers Adminer bundles plus the Redis plugin; build.sh
// stops when upstream's list changes. A request may name one of ours, at our
// server, or none at all (the start page, which connects nowhere).
$ck_adminer_servers = ck_adminer_servers();
$ck_adminer_driver = null;
foreach (['server', 'pgsql', 'sqlite', 'mssql', 'oracle', 'redis'] as $ck_adminer_id) {
    if (!isset($_GET[$ck_adminer_id])) {
        continue;
    }
    if ($ck_adminer_driver !== null || !isset($ck_adminer_servers[$ck_adminer_id])) {
        ck_adminer_refuse('only PostgreSQL and Redis are offered');
    }
    if ($_GET[$ck_adminer_id] !== $ck_adminer_servers[$ck_adminer_id]) {
        ck_adminer_refuse("only CK Dev's own server is offered");
    }
    $ck_adminer_driver = $ck_adminer_id;
}
if (isset($_GET['username']) && ($ck_adminer_driver === null || !is_string($_GET['username']))) {
    ck_adminer_refuse('choose PostgreSQL or Redis first');
}

// The login form's driver must be ours; its server is always ours, and the
// password reaches only a PostgreSQL that asks for one.
if (isset($_POST['auth'])) {
    $ck_adminer_auth = $_POST['auth'];
    if (!is_array($ck_adminer_auth) || array_filter($ck_adminer_auth, 'is_string') !== $ck_adminer_auth) {
        ck_adminer_refuse('malformed login');
    }
    $ck_adminer_login = $ck_adminer_auth['driver'] ?? '';
    if (!isset($ck_adminer_servers[$ck_adminer_login])) {
        ck_adminer_refuse('only PostgreSQL and Redis are offered');
    }
    $ck_adminer_auth['server'] = $ck_adminer_servers[$ck_adminer_login];
    if ($ck_adminer_login !== 'pgsql' || !ck_adminer_pg_password()) {
        $ck_adminer_auth['password'] = '';
    }
    unset($ck_adminer_auth['permanent']);
    $_POST['auth'] = $ck_adminer_auth;
}
// No permanent login: auth.inc.php restores passwords from this cookie.
unset($_COOKIE['adminer_permanent']);

/**
 * Adminer's documented extension hook: bootstrap.inc.php calls it once,
 * after its own drivers and before MySQL's, and uses the object it returns
 * in place of Adminer\Adminer.
 */
function adminer_object()
{
    // The Redis driver registers itself with add_driver() when included, as
    // a file in adminer-plugins/ would; that folder is never read.
    include_once __DIR__ . '/plugins/drivers/redis.php';

    // Declared here because Adminer\Adminer exists only once bootstrap runs.
    class CkAdminer extends Adminer\Adminer
    {
        /** Always our server; a password only for a PostgreSQL that asks. */
        public function credentials(): array
        {
            $server = ck_adminer_server();
            $password = \Adminer\DRIVER === 'pgsql' && ck_adminer_pg_password()
                ? (string) \Adminer\get_password()
                : '';
            return [$server, $_GET['username'], $password];
        }

        /**
         * Called after the connection succeeded. Upstream refuses an empty
         * password; our servers decide instead, and a PostgreSQL that asks
         * for one has just checked it.
         */
        public function login(string $login, #[\SensitiveParameter] string $password)
        {
            ck_adminer_server();
            if (\Adminer\DRIVER === 'pgsql' && ck_adminer_pg_password() && $password === '') {
                return \Adminer\lang('Invalid credentials.');
            }
            return true;
        }

        /** No permanent login: no key file is made. */
        public function permanentLogin(bool $create = false): string
        {
            return '';
        }

        /** No version check against www.adminer.org. */
        public function verifyVersion(): bool
        {
            return false;
        }

        /** Upstream's policy without www.adminer.org. */
        public function csp(array $csp): array
        {
            foreach ($csp as $i => $directives) {
                foreach ($directives as $name => $sources) {
                    $kept = array_diff(preg_split('~\s+~', trim($sources)), ['https://www.adminer.org']);
                    $csp[$i][$name] = $kept ? implode(' ', $kept) : "'none'";
                }
            }
            return $csp;
        }

        /**
         * Without a driver, links to our databases. With one, a form fixed
         * to its server: a username and password only where they matter,
         * and no permanent login.
         */
        public function loginForm(): void
        {
            $servers = ck_adminer_servers();
            $names = ['pgsql' => 'PostgreSQL', 'redis' => 'Redis'];
            if (!isset($servers[\Adminer\DRIVER])) {
                foreach ($servers as $driver => $server) {
                    $user = $driver === 'pgsql' ? 'postgres' : '';
                    $href = '?' . $driver . '=' . urlencode($server) . '&username=' . urlencode($user);
                    echo "<p><a href='" . \Adminer\h($href) . "'>" . \Adminer\h($names[$driver]) . "</a>\n";
                }
                return;
            }
            echo \Adminer\input_hidden('auth[driver]', \Adminer\DRIVER);
            echo \Adminer\input_hidden('auth[db]', is_string($_GET['db'] ?? null) ? $_GET['db'] : '');
            echo '<p>' . \Adminer\h($names[\Adminer\DRIVER]) . ' ' . \Adminer\h($servers[\Adminer\DRIVER]) . "\n";
            if (\Adminer\DRIVER === 'pgsql') {
                $user = $_GET['username'] ?? '';
                echo "<table class='layout'>\n";
                echo "<tr><th id='label-username'>" . \Adminer\lang('Username')
                    . "<td><input name='auth[username]' id='username' aria-labelledby='label-username' value='"
                    . \Adminer\h($user !== '' ? $user : 'postgres') . "' autocomplete='username' autocapitalize='off'>\n";
                if (ck_adminer_pg_password()) {
                    echo "<tr><th id='label-password'>" . \Adminer\lang('Password')
                        . "<td><input type='password' name='auth[password]' aria-labelledby='label-password' autofocus autocomplete='current-password'>\n";
                }
                echo "</table>\n";
            } else {
                echo \Adminer\input_hidden('auth[username]', '');
            }
            echo "<p><input type='submit' value='" . \Adminer\lang('Login') . "'>\n";
        }
    }

    return new CkAdminer();
}

// Upstream's sources include "./..." files, which PHP resolves against the
// working folder, and its static URLs are relative to the page.
chdir(__DIR__ . '/adminer');
include __DIR__ . '/adminer/index.php';

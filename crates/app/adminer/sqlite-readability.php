<?php
namespace Adminer;

// Windows can reject the permission probe even when opening the file succeeds.
function is_readable($filename) {
    if (\is_readable($filename)) {
        return true;
    }
    if (PHP_OS_FAMILY !== 'Windows' || $filename !== ($_GET['db'] ?? null) || !is_file($filename)) {
        return false;
    }
    $handle = @fopen($filename, 'rb');
    if ($handle === false) {
        return false;
    }
    fclose($handle);
    return true;
}


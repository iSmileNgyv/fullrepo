<p>Not PHP: include "missing.php";</p>
<?php
namespace App;
use App\Service\{Clock as Time, function tick};
require_once __DIR__ . '/bootstrap.php';
// use Ignored\Hidden;
$literal = 'use Ignored\Hidden;';
Time::read();
tick();
$obj->read();
duplicate();
$fn();
$obj->$name();
new $class;
include $file;
call_user_func('tick');
?>
<section>include "missing.php";</section>

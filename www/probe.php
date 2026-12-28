<?php
header('Content-Type: text/plain; charset=utf-8');
echo "ZAP reached PHP through FastCGI.\n";
echo "Script: " . $_SERVER['SCRIPT_FILENAME'] . "\n";
echo "Request URI: " . $_SERVER['REQUEST_URI'] . "\n";


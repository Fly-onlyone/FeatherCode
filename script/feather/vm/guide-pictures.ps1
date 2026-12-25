# The pictures of the user guide, taken in the Hyper-V test guest from one
# sample project, a small bookshop.
#   $env:FEATHER_VM_USER = '<guest account>'
#   pwsh script\feather\vm\guide-pictures.ps1 -Installer target\FeatherCode-x86_64.exe
#
# The pictures are of the whole screen, 1440x900, without names of their own run:
# they are cut to the window, dialog or tool window before they go into the
# guide. The functions of test-feather.ps1 and its groups are loaded from those
# files, so that there is one home for each way into the app.
#
# -Interactive keeps the guest up after the parts and runs each *.ps1 that is put
# into <report>\commands, which is how a part is written and tried without a
# restore. A file "stop" there ends the run. The file of a command is renamed to
# .done, and what it said is beside it in .out.
param(
    [string]$Installer,
    [string]$VmName = "Tiny 11",
    [string]$Snapshot = "Clean",
    [string]$Report,
    # The parts to run, in this order. Empty: all.
    [string[]]$Part,
    [switch]$Interactive,
    [string]$GitZip,
    # Memory the guest starts with, in MB. 0: what the checkpoint has.
    [int]$MemoryMb = 0
)
$ErrorActionPreference = "Stop"
if ($Part) { $Part = @($Part | ForEach-Object { $_ -split "," } | Where-Object { $_ }) }

$guestUser = $env:FEATHER_VM_USER
if (-not $guestUser) { throw "set FEATHER_VM_USER to the guest's account (and FEATHER_VM_PASSWORD, unless the account has none)" }
. (Join-Path $PSScriptRoot "Vm.ps1")
Initialize-Vm -Name $VmName -User $guestUser -Password "$env:FEATHER_VM_PASSWORD"
if ((Get-VmState) -ne "Off") { throw "the guest '$VmName' is $(Get-VmState), not Off; another run may be using it" }

$root = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
if (-not $Installer) { $Installer = Join-Path $root "target\FeatherCode-x86_64.exe" }
$Installer = (Resolve-Path -LiteralPath $Installer).Path
$setupName = [IO.Path]::GetFileNameWithoutExtension($Installer)
if (-not $Report) { $Report = Join-Path $root "target\vm-reports\guide" }
$shots = Join-Path $Report "screenshots"
$logs = Join-Path $Report "logs"
$commands = Join-Path $Report "commands"
New-Item -ItemType Directory -Force $shots, $logs, $commands | Out-Null
$Pace = 1.0
$Only = $null
$Skip = $null
$Gpu = $false
Initialize-Timing -Path (Join-Path $logs "timing.jsonl") -Pace $Pace
$results = [System.Collections.Generic.List[object]]::new()
$shotCount = 0
$starved = $false
$script:errorMark = $null

# The functions of a script, without what it does when it runs.
function Get-ScriptFunctions {
    param([string]$Path)
    $tree = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$null, [ref]$null)
    $found = $tree.FindAll({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false)
    [scriptblock]::Create((@($found | ForEach-Object { $_.Extent.Text }) -join "`n"))
}
. (Get-ScriptFunctions (Join-Path $PSScriptRoot "test-feather.ps1"))
. (Join-Path $PSScriptRoot "feature-groups.ps1")
. (Join-Path $PSScriptRoot "package-groups.ps1")

$guestHome = "C:\Users\$guestUser"
$app = New-AppSettings $guestHome
$shop = "C:\Projects\bookshop"
$tools = "C:\Tools"

# A picture of the guest's screen under its name in the guide.
function Get-GuidePicture {
    param([Parameter(Mandatory)][string]$Name, [double]$Settle = 0.8)
    Wait-ScreenSettled -TimeoutSec 6 -MinSec $Settle -What "the picture '$Name' is drawn"
    Save-Screenshot (Join-Path $shots "$Name.png") | Out-Null
    Write-Host "picture $Name"
}

function Get-Names {
    @(Get-AppElements -TimeoutSec 3 | ForEach-Object { "$($_.X),$($_.Y) $($_.Name)" })
}

function Open-ShopFile {
    param([string]$Name, [int]$Line = 1)
    Open-InApp "$shop\$Name"
    Send-Keys "ctrl+g"
    Send-Text "$Line"
    Send-Keys "enter"
    Wait-ScreenSettled -TimeoutSec 3 -What "$Name is open"
}

# The window over the whole screen above the taskbar.
function Set-Maximized {
    $window = Show-GuestWindow -ProcessName $app.Process
    if ($window.Right - $window.Left -lt (Get-GuestScreenSize).Width) { Send-Keys "win+up" }
    Wait-ScreenSettled -TimeoutSec 4 -What "the window is maximized"
}

function Set-ShopSettings {
    param([hashtable]$Extra = @{})
    $all = @{ auto_install_extensions = @{ html = $false } }
    foreach ($key in $Extra.Keys) { $all[$key] = $Extra[$key] }
    Set-GuestSettings $all
}

function Restart-Shop {
    Stop-App
    $script:openProject = ""
    Start-Feather $shop
    Set-Maximized
}

# ---------------------------------------------------------------- the bookshop
# All of it is invented.
function Get-BookshopFixture {
    $files = [ordered]@{
        "Cargo.toml"       = @'
[package]
name = "bookshop"
version = "0.3.0"
edition = "2021"
'@
        "README.md"        = @'
# Bookshop

The till and the web page of a small bookshop.

## Run

    cargo run

The requests for the web service are in `requests.http`.

## Layout

- `src/` the catalog, the orders and the prices
- `web/` the page that lists the books
- `bookshop.db` books, authors and orders
'@
        ".gitignore"       = "target/`nbookshop.db`n.idea/workspace.xml`n.idea/httpRequests/`n"
        "src\main.rs"      = @'
use bookshop::catalog::Catalog;
use bookshop::orders::Order;

fn main() {
    let catalog = Catalog::sample();
    let mut order = Order::new(1042);

    for title in ["The Salt Road", "A Year of Small Gardens"] {
        match catalog.find(title) {
            Some(book) => order.add(book, 1),
            None => eprintln!("{title} is not in the catalog"),
        }
    }

    println!("order {} holds {} books", order.number(), order.len());
    println!("to pay: {:.2} EUR", order.total_cents() as f64 / 100.0);
}
'@
        "src\lib.rs"       = @'
pub mod catalog;
pub mod orders;
pub mod pricing;
'@
        "src\catalog.rs"   = @'
/// A book that the shop sells.
#[derive(Debug, Clone, PartialEq)]
pub struct Book {
    pub title: String,
    pub author: String,
    pub price_cents: u32,
    pub in_stock: u32,
}

pub struct Catalog {
    books: Vec<Book>,
}

impl Catalog {
    pub fn new(books: Vec<Book>) -> Self {
        Self { books }
    }

    pub fn sample() -> Self {
        Self::new(vec![
            book("The Salt Road", "Ines Marlow", 1850, 12),
            book("A Year of Small Gardens", "Tobias Fenn", 2400, 4),
            book("Night Trains North", "Oda Verlaine", 1600, 0),
        ])
    }

    pub fn find(&self, title: &str) -> Option<&Book> {
        self.books.iter().find(|book| book.title == title)
    }

    pub fn available(&self) -> impl Iterator<Item = &Book> {
        self.books.iter().filter(|book| book.in_stock > 0)
    }
}

fn book(title: &str, author: &str, price_cents: u32, in_stock: u32) -> Book {
    Book {
        title: title.to_string(),
        author: author.to_string(),
        price_cents,
        in_stock,
    }
}
'@
        "src\orders.rs"    = @'
use crate::catalog::Book;
use crate::pricing::line_total;

pub struct Line {
    pub title: String,
    pub quantity: u32,
    pub unit_cents: u32,
}

pub struct Order {
    number: u32,
    lines: Vec<Line>,
}

impl Order {
    pub fn new(number: u32) -> Self {
        Self {
            number,
            lines: Vec::new(),
        }
    }

    pub fn add(&mut self, book: &Book, quantity: u32) {
        self.lines.push(Line {
            title: book.title.clone(),
            quantity,
            unit_cents: book.price_cents,
        });
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    pub fn len(&self) -> u32 {
        self.lines.iter().map(|line| line.quantity).sum()
    }

    pub fn total_cents(&self) -> u32 {
        self.lines
            .iter()
            .map(|line| line_total(line.unit_cents, line.quantity))
            .sum()
    }
}
'@
        "src\pricing.rs"   = @'
/// Three copies or more of one book are cheaper.
pub const BULK_FROM: u32 = 3;
pub const BULK_PERCENT: u32 = 5;

pub fn line_total(unit_cents: u32, quantity: u32) -> u32 {
    let full = unit_cents * quantity;
    if quantity >= BULK_FROM {
        full - full * BULK_PERCENT / 100
    } else {
        full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_copy_costs_its_price() {
        assert_eq!(line_total(1850, 1), 1850);
    }

    #[test]
    fn three_copies_are_cheaper() {
        assert_eq!(line_total(1000, 3), 2850);
    }

    #[test]
    fn no_copy_costs_nothing() {
        assert_eq!(line_total(1850, 0), 0);
    }
}
'@
        "web\index.html"   = @'
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <title>Bookshop</title>
    <link rel="stylesheet" href="style.css">
  </head>
  <body>
    <h1>On the shelves</h1>
    <ul id="books"></ul>
    <script src="app.js"></script>
  </body>
</html>
'@
        "web\style.css"    = "body {`n  font-family: system-ui, sans-serif;`n  margin: 2rem auto;`n  max-width: 40rem;`n}`n"
        "web\app.js"       = @'
async function showBooks() {
  const response = await fetch("/books");
  const books = await response.json();
  const list = document.querySelector("#books");
  for (const book of books) {
    const item = document.createElement("li");
    item.textContent = `${book.title} by ${book.author}`;
    list.append(item);
  }
}

showBooks();
'@
        "requests.http"    = @'
@server = http://localhost:8080

### The books on the shelves
GET {{server}}/books
Accept: application/json

> {%
    client.test("the shop answers", function () {
        client.assert(response.status === 200, "not 200");
    });
    client.test("three books are listed", function () {
        client.assert(response.body.length === 3, "not three");
    });
%}

### Order two copies
POST {{server}}/orders
Content-Type: application/json

{ "title": "The Salt Road", "quantity": 2 }
'@
        "scripts\report.ps1" = "Write-Output 'sold this week: 37 books'`n"
        ".idea\runConfigurations\bookshop.xml" = @'
<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="bookshop" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
    <option name="command" value="run" />
    <method v="2" />
  </configuration>
</component>
'@
        ".idea\runConfigurations\tests.xml" = @'
<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="tests" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
    <option name="command" value="test" />
    <method v="2" />
  </configuration>
</component>
'@
        ".idea\runConfigurations\weekly_report.xml" = (Get-ShellConfiguration "weekly report" "powershell -File scripts/report.ps1")
        ".idea\dataSources.xml" = @'
<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="DataSourceManagerImpl" format="xml" multifile-model="true">
    <data-source source="LOCAL" name="bookshop" uuid="bookshop-db">
      <driver-ref>sqlite.xerial</driver-ref>
      <jdbc-url>jdbc:sqlite:$PROJECT_DIR$/bookshop.db</jdbc-url>
    </data-source>
  </component>
</project>
'@
        ".idea\queries\bestsellers.sql" = @'
SELECT books.title, authors.name AS author, SUM(orders.quantity) AS sold
FROM orders
JOIN books ON books.id = orders.book_id
JOIN authors ON authors.id = books.author_id
GROUP BY books.id
ORDER BY sold DESC;

DELETE FROM orders;
'@
    }
    $script = @'
$mara = 'Mara Lindqvist <mara@example.com>'
$jonas = 'Jonas Abara <jonas@example.com>'
function Save([string]$Who, [int]$Day, [int]$Hour, [string]$Message, [string[]]$Paths) {
    $env:GIT_AUTHOR_DATE = $env:GIT_COMMITTER_DATE = '2026-12-{0:d2}T{1:d2}:15:00' -f $Day, $Hour
    $name, $mail = $Who -split ' <'
    $env:GIT_COMMITTER_NAME = $name
    $env:GIT_COMMITTER_EMAIL = $mail.TrimEnd('>')
    if ($Paths) { Invoke-Git add -- @Paths }
    Invoke-Git commit -q --author $Who -m $Message
}
function Edit-File([string]$Name, [string]$Old, [string]$New) {
    $path = Join-Path $project $Name
    [IO.File]::WriteAllText($path, [IO.File]::ReadAllText($path).Replace($Old, $New))
}
Invoke-Git init -q -b main
Invoke-Git config user.name 'Mara Lindqvist'
Invoke-Git config user.email 'mara@example.com'
Invoke-Git config core.autocrlf false
Invoke-Git config commit.gpgsign false
Save $mara 1 9 'Start the bookshop project' @('Cargo.toml', '.gitignore', 'src/lib.rs')
Save $mara 2 10 'Add the catalog of books' @('src/catalog.rs')
Save $jonas 3 14 'Add orders with one line for each book' @('src/orders.rs')
Save $jonas 4 11 'Give a discount from three copies' @('src/pricing.rs')
Save $mara 7 9 'Print the total of a sample order' @('src/main.rs')
Invoke-Git branch fix/rounding
Save $jonas 8 16 'Add the web page that lists the books' @('web')
Save $mara 9 10 'Describe how to run the shop' @('README.md')
Invoke-Git switch -q -c feature/gift-cards
Edit-File 'src\pricing.rs' 'BULK_PERCENT: u32 = 5;' "BULK_PERCENT: u32 = 10;`npub const GIFT_CARD_CENTS: [u32; 3] = [1000, 2500, 5000];"
Save $jonas 14 13 'Offer gift cards and raise the discount' @('src/pricing.rs')
Set-File 'src\giftcard.rs' "pub struct GiftCard {`n    pub balance_cents: u32,`n}`n"
Save $jonas 15 15 'Keep the balance of a gift card' @('src/giftcard.rs')
Edit-File 'README.md' '    cargo run' '    cargo run -- --gift-cards'
Save $mara 16 10 'Say how to sell gift cards' @('README.md')
Invoke-Git switch -q fix/rounding
Edit-File 'src\main.rs' 'as f64 / 100.0' 'as f32 / 100.0'
Save $mara 10 17 'Round the printed total to cents' @('src/main.rs')
Invoke-Git switch -q main
Save $mara 11 9 'Share the run configurations' @('.idea/runConfigurations', 'scripts')
Save $jonas 14 10 'Add requests for the web service' @('requests.http')
Edit-File 'src\pricing.rs' 'BULK_FROM: u32 = 3;' 'BULK_FROM: u32 = 3;' 
Edit-File 'src\pricing.rs' 'BULK_PERCENT: u32 = 5;' 'BULK_PERCENT: u32 = 7;'
Save $mara 16 11 'Raise the discount to seven percent' @('src/pricing.rs')
Save $mara 17 9 'Add the data source and a query for bestsellers' @('.idea/dataSources.xml', '.idea/queries')
$remote = 'C:\Projects\remotes\bookshop.git'
if (Test-Path $remote) { Remove-Item $remote -Recurse -Force }
Invoke-Git clone -q --bare $project $remote
Invoke-Git remote add origin $remote
Invoke-Git fetch -q origin
Invoke-Git branch -q --set-upstream-to=origin/main main
# A commit of Jonas that waits on the remote.
$other = 'C:\Projects\remotes\jonas'
if (Test-Path $other) { Remove-Item $other -Recurse -Force }
Invoke-Git clone -q $remote $other
Set-Location $other
Invoke-Git config user.name 'Jonas Abara'
Invoke-Git config user.email 'jonas@example.com'
[IO.File]::AppendAllText("$other\web\style.css", "`nli {`n  padding: 0.25rem 0;`n}`n")
Save $jonas 18 15 'Give the list of books more room' @('web/style.css')
Invoke-Git push -q origin main
Set-Location $project
Invoke-Git fetch -q origin
# Two commits that are not pushed yet.
Edit-File 'README.md' '    cargo run' "    cargo run`n    cargo test"
Save $mara 21 10 'Say how to run the tests' @('README.md')
Edit-File 'src\catalog.rs' 'book.in_stock > 0)' 'book.in_stock >= 1)'
Save $mara 22 16 'List only books that are in stock' @('src/catalog.rs')
Remove-Item Env:GIT_AUTHOR_DATE, Env:GIT_COMMITTER_DATE, Env:GIT_COMMITTER_NAME, Env:GIT_COMMITTER_EMAIL
# Work that is not committed.
Edit-File 'src\catalog.rs' '    pub fn available' "    // TODO: sort the books by title`n    pub fn available"
Edit-File 'src\orders.rs' "pub fn len(&self) -> u32 {" "/// The number of copies, not of lines.`n    pub fn len(&self) -> u32 {"
Edit-File 'src\orders.rs' '    pub fn total_cents' "    pub fn is_empty(&self) -> bool {`n        self.lines.is_empty()`n    }`n`n    // TODO: add the postage`n    pub fn total_cents"
Edit-File 'README.md' 'The till and the web page' 'The till, the stock and the web page'
Set-File 'src\wishlist.rs' "/// Books that a customer waits for.`npub struct Wishlist {`n    pub titles: Vec<String>,`n}`n"
"commits=$(@(git log --all --format=%h).Count)"
'@
    # This script can be checked out with either kind of line break. A file with both cannot be
    # shelved in part.
    foreach ($name in @($files.Keys)) { $files[$name] = $files[$name].Replace("`r`n", "`n") }
    $script = $script.Replace("`r`n", "`n")
    Get-Fixture -Project $shop -Files $files -Script $script -GitFolder $script:guestGit
}

# The rows of bookshop.db, made on this computer.
function New-BookshopDatabase {
    param([string]$Path)
    $code = @'
import random, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.executescript("""
CREATE TABLE authors(id INTEGER PRIMARY KEY, name TEXT NOT NULL, country TEXT);
CREATE TABLE books(id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL REFERENCES authors(id), title TEXT NOT NULL, year INTEGER, price_cents INTEGER, in_stock INTEGER);
CREATE TABLE orders(id INTEGER PRIMARY KEY, book_id INTEGER NOT NULL REFERENCES books(id), quantity INTEGER, ordered_on TEXT);
""")
authors = [("Ines Marlow", "Portugal"), ("Tobias Fenn", "Ireland"), ("Oda Verlaine", "Norway"), ("Ruben Castell", "Chile"), ("Hana Okabe", "Japan"), ("Petra Sollis", "Estonia")]
db.executemany("INSERT INTO authors(name, country) VALUES (?, ?)", authors)
books = [(1, "The Salt Road", 2019, 1850, 12), (2, "A Year of Small Gardens", 2022, 2400, 4), (3, "Night Trains North", 2017, 1600, 0), (4, "Letters from the Dry Coast", 2021, 1975, 7), (5, "The Paper Orchard", 2020, 1450, 9), (6, "Winter Arithmetic", 2023, 2100, 3), (1, "Harbour Lights", 2024, 1700, 15), (2, "The Quiet Allotment", 2025, 2250, 6), (4, "Maps of Rain", 2018, 1300, 2), (5, "Tea at the Last Station", 2024, 1550, 11)]
db.executemany("INSERT INTO books(author_id, title, year, price_cents, in_stock) VALUES (?, ?, ?, ?, ?)", books)
random.seed(7)
db.executemany("INSERT INTO orders(book_id, quantity, ordered_on) VALUES (?, ?, ?)", [(random.randint(1, 10), random.choice([1, 1, 1, 2, 3]), "2026-12-%02d" % (1 + i // 3)) for i in range(64)])
db.commit()
'@
    Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    $code | uv run -q --no-project python -I - $Path
    if ($LASTEXITCODE) { throw "the database was not made" }
}

$parts = [ordered]@{}
# ---------------------------------------------------------------- parts
# Where a control has no accessible name, it is clicked at its place on the screen of 1440x900.
function Wait-Still {
    param([double]$MinSec = 2, [int]$TimeoutSec = 30)
    Wait-ScreenStill -TimeoutSec $TimeoutSec -MinSec $MinSec -QuietMs 2000 -What "the page stands still"
}

# The window has no maximized picture without this, and a run of the app is not left behind.
function Open-Welcome {
    Stop-App
    $script:openProject = ""
    Start-GuestExe -Exe "$($app.Target)\feathercode.exe"
    [void](Wait-Until -What "the app's window" -TimeoutSec 90 { @(Get-AppWindows).Count })
    Wait-Still 5
    Set-Maximized
}

function Close-Docks {
    Invoke-Palette "workspace: close all docks"
}

# The stand-ins of the guest, which has no cargo and no agent. The made-up claude
# loses every line that would pass for an answer: it only reports its states.
function Install-StandIns {
    $cargo = @'
function Say([string[]]$Lines) { foreach ($line in $Lines) { [Console]::Out.WriteLine($line) } }
Say '   Compiling bookshop v0.3.0 (C:\Projects\bookshop)'
Start-Sleep -Milliseconds 700
if ($args[0] -eq 'run') {
    Say '    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.84s', '     Running `target\debug\bookshop.exe`', 'order 1042 holds 2 books', 'to pay: 42.50 EUR'
    exit 0
}
if ($args[0] -ne 'test') { exit 0 }
Say '    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.12s', '     Running unittests src\lib.rs (target\debug\deps\bookshop-5f1c2a9d0b7e4c13.exe)', ''
Say 'running 4 tests', 'test pricing::tests::no_copy_costs_nothing ... ok', 'test pricing::tests::one_copy_costs_its_price ... ok', 'test pricing::tests::three_copies_are_cheaper ... ok', 'test pricing::tests::the_discount_rounds_down ... FAILED'
Say '', 'failures:', '', '---- pricing::tests::the_discount_rounds_down stdout ----', '', "thread 'pricing::tests::the_discount_rounds_down' panicked at src\pricing.rs:36:9:", 'assertion `left == right` failed', '  left: 930', ' right: 929', '', 'failures:', '    pricing::tests::the_discount_rounds_down', ''
Say 'test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s'
exit 101
'@
    # Not cargo.ps1: PowerShell would take it before cargo.cmd and refuse to run it.
    Set-GuestFile "$tools\bin\cargo-impl.ps1" $cargo
    Set-GuestFile "$tools\bin\cargo.cmd" "@powershell -NoProfile -ExecutionPolicy Bypass -File `"%~dp0cargo-impl.ps1`" %*`r`n"

    $agent = [IO.File]::ReadAllText((Join-Path $PSScriptRoot "made-up-claude.ps1"))
    $from = $agent.IndexOf('Write-Host "Made-up claude')
    $to = $agent.IndexOf("Invoke-Hooks 'SessionEnd'")
    $loop = @'
while ($true) {
    Write-Host -NoNewline '> '
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    if (-not $line.Trim()) { continue }
    Invoke-Hooks 'UserPromptSubmit' @{ prompt = $line }
    if ($line.EndsWith('?')) { Invoke-Hooks 'PermissionRequest' @{ tool_name = 'Bash' } }
    elseif ($line.StartsWith('Explain')) { Invoke-Hooks 'Stop' }
    else { Start-Sleep -Seconds 1200; Invoke-Hooks 'Stop' }
}

'@
    Set-GuestFile "$tools\bin\claude-impl.ps1" ($agent.Substring(0, $from) + $loop + $agent.Substring($to))
    Set-GuestFile "$tools\bin\claude.cmd" ($script:claudeCommand.Replace('made-up-claude.ps1', 'claude-impl.ps1') + "`r`n")

    $server = @'
$listener = New-Object System.Net.HttpListener
$listener.Prefixes.Add('http://localhost:8080/')
$listener.Start()
while ($true) {
    $context = $listener.GetContext()
    $body = '[{"title":"The Salt Road","author":"Ines Marlow","inStock":12},{"title":"A Year of Small Gardens","author":"Tobias Fenn","inStock":4},{"title":"Harbour Lights","author":"Ines Marlow","inStock":15}]'
    $bytes = [Text.Encoding]::UTF8.GetBytes($body)
    $context.Response.ContentType = 'application/json'
    $context.Response.OutputStream.Write($bytes, 0, $bytes.Length)
    $context.Response.Close()
}
'@
    Set-GuestFile "$tools\server.ps1" $server
    [void](Invoke-GuestCode -Code "Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','$tools\server.ps1'")
}

function Invoke-InShop {
    param([string]$Code)
    $all = "`$env:Path='$($script:guestGit);'+`$env:Path`nSet-Location '$shop'`n$Code`n`$global:LASTEXITCODE=0"
    [void](Invoke-GuestCode -Code $all)
}

$parts["install"] = {
    Install-GuestGit
    [void](Invoke-GuestCode -Code "[Environment]::SetEnvironmentVariable('ZED_EXPERIMENTAL_A11Y','1','User'); New-Item -ItemType Directory -Force C:\Projects\remotes, '$tools\bin' | Out-Null")
    Start-GuestExe -Exe "C:\Windows\explorer.exe" -Arguments $guestSetup
    Hold-For 20 -Reason "SmartScreen shows its window"
    Get-GuidePicture "install-smartscreen"
    [void](Invoke-GuestControl "More info")
    Get-GuidePicture "install-smartscreen-run" 3
    [void](Invoke-GuestControl "Run anyway")
    $setup = Wait-Until -What "the setup wizard's window" -TimeoutSec 60 -IntervalMs 1000 { Find-SetupWindow }
    Show-GuestWindow -ProcessName $setup | Out-Null
    Get-GuidePicture "install-wizard-license" 2
    [void](Send-WizardKeys -Process $setup -Keys "alt+a" -Advance "enter")
    [void](Send-WizardKeys -Process $setup -Advance "enter")
    Get-GuidePicture "install-wizard-tasks" 1
    [void](Send-WizardKeys -Process $setup -Advance "enter")
    $finished = "if ((Test-Path '$($app.Target)\unins000.dat') -and (Get-ChildItem `"`$env:APPDATA\Microsoft\Windows\Start Menu\Programs`" -Recurse -Filter Feather.lnk)) {'finished'}"
    [void](Wait-Until -What "the install is done" -TimeoutSec 300 -IntervalMs 3000 { (Invoke-GuestScript -InProcess -Script $finished).Output -match 'finished' })
    Wait-Still 3 60
    [void](Invoke-GuestScript -Script "Get-Process -Name '$setupName*' | Stop-Process -Force")
    Open-Welcome
    Get-GuidePicture "welcome-first-start"
}

$parts["project"] = {
    Stop-App
    $seed = Join-Path $logs "bookshop.db"
    New-BookshopDatabase $seed
    [void](Invoke-GuestCode -Code (Get-BookshopFixture) -TimeoutSec 150)
    Copy-ToGuest -Path $seed -GuestDirectory $shop
    Set-GuestSettings @{ session = @{ trust_all_worktrees = $false } }
    Start-Feather $shop
    Set-Maximized
    Get-GuidePicture "trust-question" 3
    Select-Named "Trust and Continue"
    Set-ShopSettings
}

$parts["window"] = {
    Open-InApp "$shop\src\pricing.rs"
    Open-InApp "$shop\src\orders.rs"
    Open-ShopFile "src\catalog.rs" 36
    Get-GuidePicture "main-window" 3
    Send-Keys "ctrl+f12"
    Get-GuidePicture "file-structure" 2
    Send-Keys "esc"
    Send-Keys "shift", "shift"
    Send-Text "book"
    Get-GuidePicture "search-everywhere" 3
    Send-Keys "esc"
    Send-Keys "ctrl+shift+f"
    Send-Text "quantity"
    Get-GuidePicture "find-in-files" 3
    Send-Keys "esc"
}

$parts["git"] = {
    Send-Keys "alt+9"
    Start-Sleep 1
    Send-Keys "alt+backtick"
    Get-GuidePicture "branch-popup" 3
    Send-Keys "esc"
    # Alt+9 focuses the log, so that Shift+Escape hides it and not another window.
    Send-Keys "alt+9"
    Send-Keys "shift+esc"
    Send-Keys "ctrl+k"
    Wait-Still 2
    # A second changelist with README.md, the fourth row.
    Send-Keys "alt+insert"
    Start-Sleep 1
    Send-Text "Docs"
    Send-Keys "enter"
    Start-Sleep 1
    Send-Click -X 172 -Y 212
    Send-Keys "alt+shift+m"
    Start-Sleep 1
    Send-Text "Docs"
    Send-Keys "enter"
    Get-GuidePicture "commit-window-changelists" 2
    # The row of orders.rs, its difference, and two lines of the second chunk unticked.
    Send-Click -X 180 -Y 189
    Send-Keys "ctrl+d"
    Wait-Still 2
    Send-Click -X 933 -Y 618
    Send-Click -X 933 -Y 635
    Send-Click -X 215 -Y 750
    Send-Text "Count the copies of an order"
    Move-Pointer -X 700 -Y 780
    Get-GuidePicture "commit-diff-lines" 2
    Send-Click -X 153 -Y 164
    Send-Keys "ctrl+shift+h"
    Start-Sleep 3
    Send-Keys "ctrl+2"
    Start-Sleep 1
    Send-Keys "down", "right", "down"
    Get-GuidePicture "shelf" 3
    Send-Keys "home", "ctrl+alt+u"
    Start-Sleep 3
    Send-Keys "ctrl+1"
    Send-Keys "shift+esc"
    Send-Keys "ctrl+f4"
    Send-Keys "ctrl+t"
    Get-GuidePicture "update-project" 3
    Send-Keys "enter"
    Wait-Still 4
    Send-Keys "shift+esc"
    Send-Keys "ctrl+shift+k"
    Wait-Still 2
    Send-Click -X 960 -Y 162
    Get-GuidePicture "push-commits" 2
    Send-Keys "esc"
    Send-Keys "ctrl+f4"
    Invoke-InShop @'
Remove-Item .idea\shelf -Recurse -Force -ErrorAction SilentlyContinue
function Save($m,$d,$f){ $env:GIT_AUTHOR_DATE=$env:GIT_COMMITTER_DATE="2026-12-${d}T11:30:00"; git add -- $f; git commit -q -m $m }
Add-Content web\app.js "`n// Books that are sold out stay off the page."
Save 'Note why sold out books are hidden' 23 web/app.js
Add-Content web\style.css "`nh1 {`n  font-weight: 600;`n}"
Save 'Make the heading lighter' 23 web/style.css
Add-Content requests.http "`n### One book`nGET {{server}}/books/1"
Save 'Ask for one book' 24 requests.http
Add-Content web\style.css "`nli:hover {`n  background: #f4f1ea;`n}"
Save 'fix hover' 24 web/style.css
'@
    Send-Keys "alt+9"
    Start-Sleep 2
    Send-Drag -FromX 700 -FromY 481 -ToX 700 -ToY 300
    # "Make the heading lighter", for its details; then the menu of the row below.
    Send-Click -X 660 -Y 478
    Get-GuidePicture "git-log-details" 2
    Send-Click -X 660 -Y 504 -Button right
    Select-Named "Interactively Rebase from Here*"
    Wait-Still 2
    Send-Click -X 374 -Y 184
    Send-Click -X 475 -Y 137
    Send-Click -X 348 -Y 232
    Send-Click -X 436 -Y 137
    Get-GuidePicture "interactive-rebase" 2
    Send-Keys "esc"
    Start-Sleep 1
    Send-Keys "alt+9"
    Send-Keys "shift+esc"
    # The merge does not start over a change of README.md.
    Invoke-InShop "git checkout -q -- README.md"
    Invoke-Palette "git: merge branch"
    Send-Text "feature/gift-cards"
    Send-Keys "enter"
    Wait-Still 4
    Get-GuidePicture "conflicts-dialog" 2
    Send-Click -X 390 -Y 222
    Send-Click -X 1064 -Y 509
    Wait-Still 2
    Get-GuidePicture "merge-window" 2
    Send-Keys "esc", "esc"
    Invoke-InShop @'
git merge --abort
$p = Join-Path (Get-Location).Path 'src\pricing.rs'
$s = [IO.File]::ReadAllText($p).TrimEnd()
[IO.File]::WriteAllText($p, $s.Substring(0, $s.Length - 1) + "`n    #[test]`n    fn the_discount_rounds_down() {`n        assert_eq!(line_total(333, 3), 929);`n    }`n}`n")
git commit -q -am 'Test that the discount rounds down'
'@
}

$parts["run"] = {
    Install-StandIns
    $script:guestExtraPath = "$tools\bin"
    Restart-Shop
    Close-Docks
    Open-ShopFile "src\pricing.rs" 34
    Send-Keys "alt+shift+f10"
    Get-GuidePicture "run-widget" 2
    Send-Keys "esc"
    Invoke-Palette "feather run: edit configurations"
    Get-GuidePicture "run-configurations-dialog" 3
    Send-Keys "esc"
    Send-Keys "alt+shift+f10"
    Start-Sleep 1
    Send-Text "tests"
    Start-Sleep 1
    Send-Keys "enter"
    Wait-Still 6
    Invoke-NamedControl "Show Passed" | Out-Null
    Get-GuidePicture "test-tree" 3
    Send-Keys "shift+esc"
    Send-Keys "alt+shift+f10"
    Start-Sleep 1
    Send-Text "bookshop"
    Send-Keys "enter"
    Wait-Still 5
    Get-GuidePicture "run-window" 2
    Send-Keys "shift+esc"
    Open-ShopFile "src\orders.rs" 50
    Send-Keys "ctrl+f8"
    Send-Keys "ctrl+g"
    Send-Text "37"
    Send-Keys "enter"
    Send-Keys "ctrl+f8"
    Send-Keys "ctrl+shift+f8"
    Get-GuidePicture "breakpoints-dialog" 2
    Send-Keys "esc"
    Send-Keys "alt+f12"
    Wait-Still 4
    Send-Text "git switch "
    Send-Keys "ctrl+space"
    Get-GuidePicture "terminal-completion" 3
    Send-Keys "esc", "esc", "ctrl+c"
    Send-Keys "shift+esc"
}

$parts["database"] = {
    Close-Docks
    Show-DatabaseWindow
    Send-Keys "home", "right"
    Wait-Still 2
    # Rows: bookshop, main, tables, authors, books, orders.
    Send-Keys "home", "down"
    Send-Keys "ctrl+alt+shift+u"
    Wait-Still 2
    Get-GuidePicture "database-diagram" 2
    Send-Keys "ctrl+f4"
    Show-DatabaseWindow
    Send-Keys "home", "down", "down", "down", "down", "enter"
    Wait-Still 2
    Get-GuidePicture "database-table" 2
    Open-ShopFile ".idea\queries\bestsellers.sql" 2
    # Choose a Data Source, then its only entry.
    Send-Click -X 127 -Y 97
    Start-Sleep 1
    Send-Click -X 100 -Y 126
    Start-Sleep 1
    Send-Click -X 500 -Y 400
    Send-Keys "ctrl+g"
    Send-Text "2"
    Send-Keys "enter"
    Send-Keys "ctrl+enter"
    Wait-Still 2
    Get-GuidePicture "database-console" 2
    Send-Keys "ctrl+g"
    Send-Text "8"
    Send-Keys "enter"
    Send-Keys "ctrl+enter"
    Wait-Still 2
    Get-GuidePicture "database-delete-question" 2
    Send-Keys "esc"
}

$parts["http"] = {
    Close-Docks
    Open-ShopFile "requests.http" 5
    Send-Keys "ctrl+shift+f10"
    Wait-Still 3
    Get-GuidePicture "http-response" 2
}

$parts["views"] = {
    Close-Docks
    Open-ShopFile "src\catalog.rs" 36
    Show-ToolWindow -Key "alt+1" -Marker "Collapse All"
    # The row of catalog.rs.
    Send-Click -X 137 -Y 357 -Button right
    Get-GuidePicture "project-menu" 2
    Send-Keys "esc"
    # One tool window only, so that "Options" is that of the Project window.
    Invoke-Palette "workspace: close all docks"
    Show-ToolWindow -Key "alt+1" -Marker "Collapse All"
    Set-ViewMode "Float"
    Move-Pointer -X 900 -Y 700
    Get-GuidePicture "floating-tool-window" 2
    Set-ViewMode "Dock Pinned"
    Send-Click -X 98 -Y 333
    Send-Keys "alt+insert"
    Get-GuidePicture "new-file-menu" 2
    Send-Keys "esc"
    Set-ShopSettings @{ theme = @{ mode = "light"; light = "Material Lighter Contrast"; dark = "Material Oceanic Contrast" } }
    Wait-Still 3
    Get-GuidePicture "light-theme" 2
    Set-ShopSettings
    Wait-Still 2
    Close-Docks
    Invoke-Palette "feather todo: toggle focus"
    Get-GuidePicture "todo-window" 2
    Send-Keys "shift+esc"
    Open-ShopFile "src\pricing.rs" 1
    Send-Keys "ctrl+end"
    Send-Keys "enter"
    Send-Keys "ctrl+j"
    Get-GuidePicture "live-templates" 2
    Send-Keys "esc", "ctrl+z", "ctrl+z"
    Open-ShopFile "src\orders.rs" 30
    Send-Keys "enter"
    Send-Text "// Numbers start at 1000."
    Send-Keys "ctrl+s"
    Start-Sleep 2
    Invoke-Palette "local history: show history"
    Wait-Still 2
    # The oldest entry, so that the difference shows.
    $oldest = @(Get-AppElements -TimeoutSec 3 | Where-Object { $_.Name -like "*Different from Git*" })
    if ($oldest) { Send-Click -X $oldest[0].X -Y $oldest[0].Y } else { Send-Click -X 130 -Y 480 }
    Move-Pointer -X 900 -Y 500
    Start-Sleep 1
    Send-Scroll -5
    Get-GuidePicture "local-history" 2
    Send-Keys "ctrl+f4"
}

$parts["settings"] = {
    Send-Keys "ctrl+alt+s"
    Wait-Still 3
    Get-GuidePicture "settings" 2
    Send-Keys "alt+f4"
    Invoke-Palette "zed: open keymap"
    Wait-Still 3
    Send-Click -X 800 -Y 274
    Send-Text "commit"
    Get-GuidePicture "keymap" 3
    Send-Keys "alt+f4"
    Invoke-Palette "backup and sync: open settings"
    Wait-Still 2
    Get-GuidePicture "backup-and-sync" 2
    Send-Keys "alt+f4"
    # A made-up configuration of a JetBrains IDE, with names that fit a guide.
    $fixture = (Get-JetbrainsFixture -Root "$guestHome\AppData\Roaming\JetBrains").Replace('VM Child', 'My Keys').Replace('VM Night', 'Evening')
    [void](Invoke-GuestCode -Code $fixture)
    Invoke-Palette "feather: import jetbrains settings"
    Wait-Still 2
    Get-GuidePicture "jetbrains-import" 2
    Send-Keys "esc"
}

$parts["tray"] = {
    Close-Docks
    Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe"
    Hold-For 8 -Reason "the tray's window and the list of releases"
    $popup = Get-TrayPopupWindow
    if (-not $popup) {
        Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe"
        Hold-For 6 -Reason "the tray's window"
        $popup = Get-TrayPopupWindow
    }
    Set-TrayFocus $popup
    Get-GuidePicture "tray-tools" 3
    Show-TrayOlderVersions $popup
    Get-GuidePicture "tray-older-versions" 3
    Send-Keys "esc"
    if (-not (Get-TrayPopupWindow)) {
        Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe"
        Hold-For 5 -Reason "the tray's window"
    }
    Show-TrayProjects (Get-TrayPopupWindow)
    Get-GuidePicture "tray-projects" 2
    Send-Keys "esc", "esc"
}

function New-TerminalAgent {
    param([string]$Prompt)
    Select-Named "Agents and Presets"
    if (-not (Invoke-NamedControl "Claude Code in Terminal" -NoClick -TimeoutSec 4)) {
        Send-Keys "esc"
        Start-Sleep 3
        Select-Named "Agents and Presets"
    }
    Select-Named "Claude Code in Terminal"
    Start-Sleep 5
    Send-Text $Prompt
    Send-Keys "enter"
    Start-Sleep 3
}

$parts["agents"] = {
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Send-Keys "esc", "esc"
    Invoke-Palette "feather sessions: new session in worktree"
    Wait-Still 2
    Send-Text "Add gift card totals to the till"
    Get-GuidePicture "new-session-dialog" 2
    Send-Keys "esc"
    Select-Named "Agents and Presets"
    Start-Sleep 3
    Get-GuidePicture "agent-menu" 2
    Send-Keys "esc"
    New-TerminalAgent "Explain how the discount is worked out"
    New-TerminalAgent "May the web page show sold out books?"
    New-TerminalAgent "Add gift card totals to the till"
    Select-Named "Agent Sessions"
    Get-GuidePicture "agent-sessions" 3
    Invoke-Palette "feather: quit"
    Get-GuidePicture "exit-question" 3
    Send-Keys "esc"
    Start-Sleep 1
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Send-Keys "alt+f4"
    Start-Sleep 3
    Get-GuidePicture "agents-still-working-notification" 1
    Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe"
    Start-Sleep 6
    Get-GuidePicture "tray-agents" 2
    [void](Invoke-GuestCode -Code "Get-Process feathercode, feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force; Get-CimInstance Win32_Process -Filter `"Name='powershell.exe'`" | Where-Object { `$_.CommandLine -match 'claude-impl' } | ForEach-Object { Stop-Process -Id `$_.ProcessId -Force }; Remove-Item `"`$env:LOCALAPPDATA\FeatherCode\background_agents.json`" -Force -ErrorAction SilentlyContinue" -InProcess)
    $script:openProject = ""
}

$parts["background-image"] = {
    Set-ShopSettings
    # Not in the profile: the path is in the picture.
    New-GuestPicture "C:\Pictures\evening.png" 1600 900
    Open-ShopFile "src\catalog.rs" 36
    Invoke-Palette "set background image"
    Send-Text "C:\Pictures\evening.png"
    Get-GuidePicture "background-image" 3
    Send-Keys "esc", "esc"
}

# A stopped Python program with its values at the line ends. The debugger comes from the internet.
$parts["debug-window"] = {
    $installer = Get-CachedDownload "https://www.python.org/ftp/python/3.14.11/python-3.14.11-amd64.exe" (Join-Path $root "target\vm-cache") `
        -Sha256 "6151191BC5710E215E92EDD214056313415330105E563C8028B78054539DABAE"
    Copy-ToGuest -Path $installer -GuestDirectory "C:\vmtest\download"
    $code = @'
$process = Start-Process 'C:\vmtest\download\python-3.14.11-amd64.exe' -ArgumentList '/quiet', 'InstallAllUsers=0', 'PrependPath=1', 'Include_test=0', 'Include_doc=0', 'Include_tcltk=0' -PassThru
$null = $process.Handle
if (-not $process.WaitForExit(360000)) { throw 'the installer still runs' }
New-Item -ItemType Directory -Force 'C:\Projects\totals' | Out-Null
[IO.File]::WriteAllText('C:\Projects\totals\main.py', (@('prices = {"novel": 12.5, "atlas": 30.0, "comic": 4.0}', '', '',
    'def total(cart):', '    result = 0.0', '    for title, count in cart.items():', '        price = prices[title]', '        result += price * count', '    return result', '', '',
    'cart = {"novel": 2, "atlas": 1, "comic": 3}', 'amount = total(cart)', 'print(f"Total: {amount:.2f}")') -join "`n") + "`n")
"exit=$($process.ExitCode)"
'@
    $said = Invoke-GuestCode -Code $code -TimeoutSec 420
    if ($said -notmatch 'exit=0') { throw "Python was not installed: $said" }
    $pythonHome = "$guestHome\AppData\Local\Programs\Python\Python314"
    $script:guestExtraPath = "$pythonHome;$pythonHome\Scripts"
    Stop-App
    $script:openProject = ""
    Set-GuestSettings
    Start-Feather "C:\Projects\totals"
    Set-Maximized
    if (Get-ControlPoint "Trust and Continue" 3) { Select-Named "Trust and Continue" }
    Open-InApp "C:\Projects\totals\main.py"
    Send-Keys "ctrl+g"
    Send-Text "8"
    Send-Keys "enter", "ctrl+f8"
    Invoke-Palette "workspace: close all docks"
    Send-Keys "shift+f9"
    $stopped = Wait-Name "Add to Watches" 180
    if (-not $stopped.Ok) { throw "the program did not stop: $($stopped.Names)" }
    Send-Keys "f9"
    # The variables of the second stop come after the screen has stood still once.
    Start-Sleep -Seconds 8
    Get-GuidePicture "debug-window" 4
    Send-Keys "ctrl+f2"
}

$parts["welcome"] = {
    Open-Welcome
    Get-GuidePicture "welcome-screen" 2
    Select-Named "New Project"
    Select-Named "Rust"
    # The location field, so that no account's name is in the picture.
    Send-Click -X 600 -Y 264
    Send-Keys "ctrl+a"
    Send-Text "C:\Projects"
    Send-Click -X 600 -Y 228
    Get-GuidePicture "new-project" 2
}

$parts["repositories"] = {
    $suite = "C:\Projects\bookshop-suite"
    $code = @'
$env:Path = '__GIT__;' + $env:Path
if (Test-Path '__SUITE__') { Remove-Item '__SUITE__' -Recurse -Force }
function Save([string]$Repository, [string]$Who, [int]$Day, [int]$Hour, [string]$Message) {
    $env:GIT_AUTHOR_DATE = $env:GIT_COMMITTER_DATE = '2026-12-{0:d2}T{1:d2}:20:00' -f $Day, $Hour
    $mail = ($Who -split ' ')[0].ToLower() + '@example.com'
    $folder = Join-Path '__SUITE__' $Repository
    if (-not (Test-Path "$folder\.git")) { git init -q -b main $folder; git -C $folder config core.autocrlf false }
    Add-Content "$folder\notes.md" $Message
    git -C $folder add -A
    git -C $folder -c user.name="$Who" -c user.email=$mail commit -q -m $Message
}
$mara = 'Mara Lindqvist'
$jonas = 'Jonas Abara'
Save 'till' $mara 1 9 'Start the till'
Save 'web' $jonas 2 10 'Start the web page'
Save 'stock' $mara 3 11 'Start the stock list'
Save 'till' $jonas 4 14 'Add up the lines of an order'
Save 'web' $jonas 7 16 'List the books on the page'
Save 'stock' $mara 8 9 'Count the copies on the shelves'
Save 'till' $mara 9 15 'Print the receipt'
git -C '__SUITE__\till' branch feature/receipts
git -C '__SUITE__\web' branch feature/receipts
Save 'web' $mara 10 10 'Show which books are sold out'
Save 'stock' $jonas 11 13 'Warn when two copies are left'
Save 'till' $jonas 14 11 'Give a discount from three copies'
Save 'web' $jonas 15 17 'Give the list more room'
Save 'stock' $mara 16 9 'Order from the publisher once a week'
Save 'till' $mara 17 16 'Round the total to cents'
$global:LASTEXITCODE = 0
'@.Replace('__GIT__', $script:guestGit).Replace('__SUITE__', $suite)
    [void](Invoke-GuestCode -Code $code -TimeoutSec 120)
    Set-ShopSettings
    $script:openProject = ""
    Start-Feather $suite
    Set-Maximized
    Send-Keys "alt+9"
    Start-Sleep 2
    Send-Drag -FromX 700 -FromY 481 -ToX 700 -ToY 300
    Get-GuidePicture "git-log-repositories" 3
}

# ---------------------------------------------------------------- run
function Start-GuideGuest {
    $script:videoBefore = Get-VMVideo -VMName $VmName
    Restore-Guest -Snapshot $Snapshot
    Set-VMVideo -VMName $VmName -ResolutionType Single -HorizontalResolution 1440 -VerticalResolution 900
    Start-Guest -MemoryMb $MemoryMb -MinMemoryMb 2048
    Wait-Guest -TimeoutSec 600
    [void](Wait-GuestIdle -BelowPercent 25 -TimeoutSec 30)
    $size = Get-GuestScreenSize
    Write-Host "guest screen: $($size.Width)x$($size.Height)"
}

function Stop-GuideGuest {
    Stop-Guest
    $before = $script:videoBefore
    if ($before) {
        Set-VMVideo -VMName $VmName -ResolutionType $before.ResolutionType -HorizontalResolution $before.HorizontalResolution -VerticalResolution $before.VerticalResolution
    }
    Write-Host "guest: $(Get-VmState)"
}

Initialize-FeatureGroups -GitZip $GitZip -Cache (Join-Path $root "target\vm-cache")
try {
    Start-GuideGuest
    Copy-ToGuest -Path $Installer -GuestDirectory "$guestHome\Downloads" -MarkDownloaded
    $guestSetup = "$guestHome\Downloads\$(Split-Path -Leaf $Installer)"
    foreach ($name in $(if ($Part) { $Part } else { @($parts.Keys) })) {
        Write-Host "== $name $(Get-Date -Format HH:mm:ss)"
        try { & $parts[$name] } catch { Write-Host "part $name failed: $($_.Exception.Message)" }
    }
    if ($Interactive) {
        Write-Host "waiting for commands in $commands"
        while (-not (Test-Path (Join-Path $commands "stop"))) {
            $next = Get-ChildItem $commands -Filter "*.ps1" | Sort-Object Name | Select-Object -First 1
            if (-not $next) { Start-Sleep -Milliseconds 500; continue }
            $out = [IO.Path]::ChangeExtension($next.FullName, ".out")
            try { . $next.FullName *>&1 | Out-String -Width 400 -Stream | Set-Content $out }
            catch { Add-Content $out "ERROR $($_.Exception.Message)`n$($_.ScriptStackTrace)" }
            Move-Item -LiteralPath $next.FullName ([IO.Path]::ChangeExtension($next.FullName, ".done")) -Force
        }
    }
} finally {
    Stop-GuideGuest
}

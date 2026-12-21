# Capture the result in a private session: $jwt = ./scripts/issue_jwt.ps1 aiws-dev-jwt
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidatePattern('^[^-]')]
    [string] $ProfileName
)

$ErrorActionPreference = 'Stop'
$options = @('--profile', $ProfileName, '--region', 'ap-northeast-1',
    '--no-cli-pager', '--no-cli-auto-prompt', '--output', 'text')
$caller = aws sts get-caller-identity @options --query Arn
if ($LASTEXITCODE -ne 0 -or $caller -isnot [string]) {
    throw 'Could not verify the AWS caller.'
}
$audience = switch -CaseSensitive -Wildcard ($caller) {
    'arn:aws:sts::741297776677:assumed-role/aiws-dev-jwt/?*' { 'https://dev-aiws.ikuma.cloud' }
    'arn:aws:sts::211307046118:assumed-role/aiws-stg-jwt/?*' { 'https://stg-aiws.ikuma.cloud' }
    'arn:aws:sts::722285836028:assumed-role/aiws-prod-jwt/?*' { 'https://aiws.ikuma.cloud' }
    default { throw 'Select the AIWS JWT role for the matching AWS account.' }
}

$jwt = aws sts get-web-identity-token @options --audience $audience `
    --signing-algorithm RS256 --duration-seconds 300 --query WebIdentityToken
if ($LASTEXITCODE -ne 0 -or $jwt -isnot [string] -or $jwt -cnotmatch '^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$') {
    throw 'STS did not return a compact JWT.'
}
$jwt

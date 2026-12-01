// VS Code-un `scmActionButton` təklif API-si (vscode.proposed.scmActionButton.d.ts-in qısa surəti).
// İşləməsi üçün redaktorun argv.json-unda `enable-proposed-api` bu plugin üçün açılmalıdır.
import 'vscode';

declare module 'vscode' {
    export interface SourceControlActionButton {
        command: Command & { shortTitle?: string };
        secondaryCommands?: Command[][];
        description?: string;
        enabled: boolean;
    }

    export interface SourceControl {
        actionButton?: SourceControlActionButton;
    }
}

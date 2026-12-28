// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#include <Application.h>
#include <MimeType.h>
#include <stdio.h>

int main() {
    BApplication app("application/x-vnd.RenkuOS-PreviewMimeSetup");

    static const char* const kMimeTypes[] = {
        "application/pdf",
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "image/bmp",
        "image/x-ms-bmp",
    };

    const char* kPreferredSig = "application/x-vnd.RenkuOS-Preview";
    int okCount = 0;
    for (const char* typeStr : kMimeTypes) {
        BMimeType mime(typeStr);
        if (mime.InitCheck() != B_OK)
            continue;
        if (!mime.IsInstalled())
            mime.Install();
        if (mime.SetPreferredApp(kPreferredSig) == B_OK)
            okCount++;
    }
    printf("[OK] Registered Preview as preferred app for %d MIME types\n", okCount);
    return 0;
}

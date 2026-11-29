#!/usr/bin/env python3
"""Build the unsigned pre-made iOS Shortcuts for Lightning.

    python3 packaging/ios-shortcuts/build_shortcuts.py [--out DIR]

writes three Shortcuts as property lists (WFWorkflowActions), one per file:

    send-clipboard.shortcut   发送剪贴板   POST the clipboard to /api/v1/clipboard
    pull-clipboard.shortcut   拉取剪贴板   GET /api/v1/clipboard?format=raw, copy it
    send-files.shortcut       发送文件     share sheet input, one POST /api/v1/files each

They are unsigned: iOS only imports signed Shortcuts. Sign them on a Mac with
`sign.sh` (``shortcuts sign --mode anyone``) or import and share them via iCloud; see
README.md.

First run: each Shortcut looks for ``Lightning.json`` in the Shortcuts folder of iCloud
Drive (On My iPhone when iCloud Drive is off). Without it, it asks the user to scan the
setup QR the desktop shows (``{"v":1,"url":"https://<label>.local:53318","token":...}``)
and saves what it scanned there, so later runs, and the other two Shortcuts, do not ask.
"""

from __future__ import annotations

import argparse
import plistlib
import uuid
from pathlib import Path

CONFIG_FILE = "Lightning.json"
# A client version recent iOS releases write; older Shortcuts apps import newer files too.
CLIENT_VERSION = "2607.0.2"
OBJECT_REPLACEMENT = "￼"


class Builder:
    """Collects actions; each action that produces output gets a UUID to refer to it by."""

    def __init__(self, name: str) -> None:
        self.name = name
        self.actions: list[dict] = []
        self._groups = 0

    def action(self, identifier: str, **parameters) -> str:
        output = str(uuid.uuid5(uuid.NAMESPACE_URL, f"lightning/{self.name}/{len(self.actions)}")).upper()
        parameters.setdefault("UUID", output)
        self.actions.append(
            {
                "WFWorkflowActionIdentifier": f"is.workflow.actions.{identifier}",
                "WFWorkflowActionParameters": parameters,
            }
        )
        return parameters["UUID"]

    def group(self) -> str:
        self._groups += 1
        return str(uuid.uuid5(uuid.NAMESPACE_URL, f"lightning/{self.name}/group/{self._groups}")).upper()


def output(uuid_: str, name: str) -> dict:
    """The output of an earlier action, as an attachment."""
    return {"Type": "ActionOutput", "OutputUUID": uuid_, "OutputName": name}


def variable(name: str) -> dict:
    return {"Type": "Variable", "VariableName": name}


def shortcut_input() -> dict:
    return {"Type": "ExtensionInput"}


def attachment(ref: dict) -> dict:
    return {"Value": ref, "WFSerializationType": "WFTextTokenAttachment"}


def text(*parts) -> dict:
    """A text field: plain strings and variable references, in order."""
    string = ""
    attachments = {}
    for part in parts:
        if isinstance(part, str):
            string += part
        else:
            attachments[f"{{{len(string)}, 1}}"] = part
            string += OBJECT_REPLACEMENT
    return {
        "Value": {"string": string, "attachmentsByRange": attachments},
        "WFSerializationType": "WFTextTokenString",
    }


# Item types of a dictionary field (headers, form), as Shortcuts writes them.
ITEM_TEXT = 0
ITEM_FILE = 5


def file_value(ref: dict) -> dict:
    """The value of a file item in a form: the variable wrapped as a token attachment
    parameter state, which is what Shortcuts itself writes (and what Cherri emits) for a
    "File" row of a form body. A bare WFTextTokenAttachment there makes `shortcuts sign`
    crash."""
    return {"Value": attachment(ref), "WFSerializationType": "WFTokenAttachmentParameterState"}


def dictionary(items: list[tuple[str, dict, int]]) -> dict:
    """A dictionary field (headers, form): (key, value, item type). Keys are text token
    strings; a text item's value is a text token string (``text(...)``), a file item's is
    ``file_value(...)``."""
    return {
        "Value": {
            "WFDictionaryFieldValueItems": [
                {"WFItemType": kind, "WFKey": text(key), "WFValue": value}
                for key, value, kind in items
            ]
        },
        "WFSerializationType": "WFDictionaryFieldValue",
    }


# What a setup code must look like: version 1 and the desktop's own `.local` address over
# HTTPS. Anything else (another host, plain HTTP, an IP address, a path) is refused, so a QR
# code from someone else cannot send the token anywhere.
SETUP_PATTERN = r"^1\|https://[a-z0-9-]+\.local:[0-9]{1,5}$"


def validate(b: Builder, source: dict, refusal: str) -> None:
    """Stop with `refusal` unless `source` (text) is a setup code of the expected shape;
    otherwise set `LightningURL` and `LightningToken` from it."""
    parsed = b.action("detect.dictionary", WFInput=attachment(source))
    values = {}
    for key in ("v", "url", "token"):
        values[key] = b.action(
            "getvalueforkey",
            WFDictionaryKey=key,
            WFGetDictionaryValueType="Value",
            WFInput=attachment(output(parsed, "Dictionary")),
        )
    # "v|url", matched as a whole.
    joined = b.action(
        "gettext",
        WFTextActionText=text(
            output(values["v"], "Dictionary Value"),
            "|",
            output(values["url"], "Dictionary Value"),
        ),
    )
    matched = b.action(
        "text.match",
        WFMatchTextPattern=SETUP_PATTERN,
        WFMatchTextCaseSensitive=True,
        text=text(output(joined, "Text")),
    )
    group = b.group()
    b.action(
        "conditional",
        GroupingIdentifier=group,
        WFControlFlowMode=0,
        # 101: "does not have any value": no match.
        WFCondition=101,
        WFInput={"Type": "Variable", "Variable": attachment(output(matched, "Matches"))},
    )
    b.action(
        "alert",
        WFAlertActionTitle="Lightning",
        WFAlertActionMessage=refusal,
        WFAlertActionCancelButtonShown=False,
    )
    b.action("exit")
    b.action("conditional", GroupingIdentifier=group, WFControlFlowMode=2)
    for key, name in (("url", "LightningURL"), ("token", "LightningToken")):
        b.action(
            "setvariable",
            WFVariableName=name,
            WFInput=attachment(output(values[key], "Dictionary Value")),
        )


NOT_A_SETUP_QR = "这不是 Lightning 的设置二维码。\nThis is not a Lightning setup QR code."
BAD_SAVED_CONFIG = (
    "保存的 Lightning 连接信息无效。请删除 iCloud 云盘「快捷指令」文件夹里的 Lightning.json，"
    "再运行一次并扫描电脑上的二维码。\n"
    "The saved Lightning connection is not valid. Delete Lightning.json in the Shortcuts "
    "folder of iCloud Drive, then run this again and scan the code on the computer."
)


def load_config(b: Builder) -> None:
    """Sets the variables `LightningURL` and `LightningToken`, asking for the setup QR the
    first time. Both what was scanned (before it is saved) and what is read back are
    checked against SETUP_PATTERN."""
    found = b.action(
        "documentpicker.open",
        WFGetFilePath=CONFIG_FILE,
        WFFileErrorIfNotFound=False,
        WFShowFilePicker=False,
    )
    group = b.group()
    b.action(
        "conditional",
        GroupingIdentifier=group,
        WFControlFlowMode=0,
        # 100: "has any value".
        WFCondition=100,
        WFInput={"Type": "Variable", "Variable": attachment(output(found, "File"))},
    )
    b.action("setvariable", WFVariableName="LightningConfig", WFInput=attachment(output(found, "File")))
    b.action("conditional", GroupingIdentifier=group, WFControlFlowMode=1)
    b.action(
        "alert",
        WFAlertActionTitle="Lightning",
        WFAlertActionMessage=(
            "第一次使用：在电脑上打开 Lightning →「设备」→「添加 iOS 快捷指令」，"
            "扫描最后一步的二维码。\n"
            "First run: on the computer open Lightning → Devices → Add iOS Shortcuts and "
            "scan the QR code of the last step."
        ),
        WFAlertActionCancelButtonShown=True,
    )
    scanned = b.action("scanbarcode")
    validate(b, output(scanned, "QR/Barcode"), NOT_A_SETUP_QR)
    named = b.action(
        "setitemname",
        WFName=CONFIG_FILE,
        WFInput=attachment(output(scanned, "QR/Barcode")),
    )
    b.action(
        "documentpicker.save",
        WFInput=attachment(output(named, "Renamed Item")),
        WFAskWhereToSave=False,
        WFFileDestinationPath=CONFIG_FILE,
        WFSaveFileOverwrite=True,
    )
    b.action("setvariable", WFVariableName="LightningConfig", WFInput=attachment(output(scanned, "QR/Barcode")))
    b.action("conditional", GroupingIdentifier=group, WFControlFlowMode=2)
    # Read back (or just scanned): checked again, so an edited or foreign file is refused.
    validate(b, variable("LightningConfig"), BAD_SAVED_CONFIG)


def authorization() -> tuple[str, dict, int]:
    return ("Authorization", text("Bearer ", variable("LightningToken")), ITEM_TEXT)


def notify(b: Builder, body: str) -> None:
    b.action("notification", WFNotificationActionTitle="Lightning", WFNotificationActionBody=body)


def send_clipboard() -> Builder:
    b = Builder("send-clipboard")
    load_config(b)
    clip = b.action("getclipboard")
    b.action(
        "downloadurl",
        WFURL=text(variable("LightningURL"), "/api/v1/clipboard"),
        WFHTTPMethod="POST",
        ShowHeaders=True,
        WFHTTPHeaders=dictionary(
            [authorization(), ("Content-Type", text("text/plain; charset=utf-8"), ITEM_TEXT)]
        ),
        WFHTTPBodyType="File",
        WFRequestVariable=attachment(output(clip, "Clipboard")),
    )
    notify(b, "已发送到电脑 · Sent to the computer")
    return b


def pull_clipboard() -> Builder:
    b = Builder("pull-clipboard")
    load_config(b)
    fetched = b.action(
        "downloadurl",
        WFURL=text(variable("LightningURL"), "/api/v1/clipboard?format=raw"),
        WFHTTPMethod="GET",
        ShowHeaders=True,
        WFHTTPHeaders=dictionary([authorization()]),
    )
    b.action("setclipboard", WFInput=attachment(output(fetched, "Contents of URL")))
    notify(b, "已拷贝电脑的剪贴板 · Copied the computer's clipboard")
    return b


def send_files() -> Builder:
    b = Builder("send-files")
    load_config(b)
    group = b.group()
    b.action(
        "repeat.each",
        GroupingIdentifier=group,
        WFControlFlowMode=0,
        WFInput=attachment(shortcut_input()),
    )
    b.action(
        "downloadurl",
        WFURL=text(variable("LightningURL"), "/api/v1/files"),
        WFHTTPMethod="POST",
        ShowHeaders=True,
        WFHTTPHeaders=dictionary([authorization()]),
        WFHTTPBodyType="Form",
        WFFormValues=dictionary([("file", file_value(variable("Repeat Item")), ITEM_FILE)]),
    )
    b.action("repeat.each", GroupingIdentifier=group, WFControlFlowMode=2)
    notify(b, "已发送到电脑 · Sent to the computer")
    return b


# (file, builder, glyph, colour, takes share sheet input)
SHORTCUTS = [
    ("send-clipboard.shortcut", send_clipboard, 59511, 4282601983, False),
    ("pull-clipboard.shortcut", pull_clipboard, 59509, 4282601983, False),
    ("send-files.shortcut", send_files, 59444, 4282601983, True),
]

FILE_INPUT_CLASSES = [
    "WFGenericFileContentItem",
    "WFImageContentItem",
    "WFPDFContentItem",
    "WFAVAssetContentItem",
    "WFRichTextContentItem",
    "WFStringContentItem",
    "WFURLContentItem",
]


def workflow(builder: Builder, glyph: int, colour: int, share_sheet: bool) -> dict:
    return {
        "WFWorkflowActions": builder.actions,
        "WFWorkflowClientVersion": CLIENT_VERSION,
        "WFWorkflowMinimumClientVersion": 900,
        "WFWorkflowMinimumClientVersionString": "900",
        "WFWorkflowIcon": {
            "WFWorkflowIconStartColor": colour,
            "WFWorkflowIconGlyphNumber": glyph,
        },
        "WFWorkflowImportQuestions": [],
        "WFWorkflowTypes": ["ActionExtension"] if share_sheet else [],
        "WFWorkflowInputContentItemClasses": FILE_INPUT_CLASSES if share_sheet else [],
        "WFWorkflowHasShortcutInputVariables": share_sheet,
        "WFWorkflowOutputContentItemClasses": [],
        "WFQuickActionSurfaces": [],
    }


def build(out: Path) -> list[Path]:
    out.mkdir(parents=True, exist_ok=True)
    written = []
    for file_name, make, glyph, colour, share_sheet in SHORTCUTS:
        path = out / file_name
        with path.open("wb") as f:
            plistlib.dump(workflow(make(), glyph, colour, share_sheet), f, fmt=plistlib.FMT_BINARY)
        written.append(path)
    return written


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--out",
        type=Path,
        default=Path(__file__).resolve().parent / "unsigned",
        help="where to write the unsigned .shortcut files (default: ./unsigned)",
    )
    args = parser.parse_args()
    for path in build(args.out):
        print(path)


if __name__ == "__main__":
    main()

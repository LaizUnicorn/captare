// Captare in the browser's right-click menu. What is clicked is handed to the Captare app on
// this computer (native messaging); the extension itself sends nothing anywhere.
const HOST = "io.github.captare.captare";
const text = (key) => chrome.i18n.getMessage(key);

const ITEMS = {
  upload_media: { contexts: ["image", "video", "audio"], message: (i) => ({ do: "upload_link", value: i.srcUrl }) },
  upload_text: { contexts: ["selection"], message: (i) => ({ do: "upload_text", value: i.selectionText }) },
  upload_link: { contexts: ["link"], message: (i) => ({ do: "upload_link", value: i.linkUrl }) },
  shorten_link: { contexts: ["link"], message: (i) => ({ do: "shorten", value: i.linkUrl }) },
  shorten_page: { contexts: ["page"], message: (i) => ({ do: "shorten", value: i.pageUrl }) },
};

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    for (const [id, item] of Object.entries(ITEMS)) {
      chrome.contextMenus.create({ id, title: text(id), contexts: item.contexts });
    }
  });
});

function failed(message) {
  chrome.notifications.create({ type: "basic", iconUrl: "icon-128.png", title: "Captare", message });
}

chrome.contextMenus.onClicked.addListener((info) => {
  const item = ITEMS[info.menuItemId];
  if (!item) return;
  chrome.runtime.sendNativeMessage(HOST, item.message(info), (answer) => {
    if (chrome.runtime.lastError) {
      console.warn(chrome.runtime.lastError.message);
      failed(text("not_found"));
    } else if (!answer?.ok) {
      failed(answer?.error || text("not_found"));
    }
  });
});

// After building the plugin, run python3 ../Wox/scripts/run_wasm_plugin_tests.py from the plugin root.
package wasm

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"sync"
	"testing"

	"wox/common/widget"
	"wox/plugin"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

type rssBridgeAPI struct {
	*plugin.APIImpl
	inst            *plugin.Instance
	t               *testing.T
	mu              sync.Mutex
	settings        map[string]string
	settingCallback func(context.Context, string, string)
	fetchedURLs     []string
	openedURLs      []string
	refreshes       int
}

func (a *rssBridgeAPI) GetTranslation(_ context.Context, key string) string { return key }
func (a *rssBridgeAPI) Log(_ context.Context, level plugin.LogLevel, msg string) {
	a.t.Logf("WASM LOG [%s]: %s", level, msg)
}
func (a *rssBridgeAPI) GetSetting(_ context.Context, key string) string {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.settings[key]
}
func (a *rssBridgeAPI) SetSetting(ctx context.Context, option plugin.SetSettingOption) plugin.SetSettingResult {
	a.mu.Lock()
	a.settings[option.Key] = option.Value
	a.mu.Unlock()
	return plugin.SetSettingResult{Success: true}
}
func (a *rssBridgeAPI) OnSettingChanged(_ context.Context, cb func(context.Context, string, string)) {
	a.mu.Lock()
	a.settingCallback = cb
	a.mu.Unlock()
}
func (a *rssBridgeAPI) OpenURL(_ context.Context, option plugin.OpenURLOption) plugin.OpenURLResult {
	if !a.inst.HasCapability(plugin.PluginCapabilityOpenURL) {
		return plugin.OpenURLResult{ErrMsg: "permission denied: open_url capability not declared"}
	}
	a.mu.Lock()
	a.openedURLs = append(a.openedURLs, option.URL)
	a.mu.Unlock()
	return plugin.OpenURLResult{Success: true}
}
func (a *rssBridgeAPI) RefreshQuery(_ context.Context, _ plugin.RefreshQueryParam) {
	a.mu.Lock()
	a.refreshes++
	a.mu.Unlock()
}

func (a *rssBridgeAPI) HttpFetch(ctx context.Context, option plugin.HttpFetchOption) plugin.HttpFetchResult {
	a.mu.Lock()
	a.fetchedURLs = append(a.fetchedURLs, option.URL)
	a.mu.Unlock()

	if err := a.inst.CanAccessNetworkURL(option.URL); err != nil {
		return plugin.HttpFetchResult{
			ErrCode: plugin.HttpFetchErrorPermissionDenied,
			ErrMsg:  err.Error(),
		}
	}
	switch option.URL {
	case "https://feed.example.com/rss.xml":
		return plugin.HttpFetchResult{
			Success:    true,
			StatusCode: 200,
			Body: `<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Example Feed</title>
<item><title>Hello RSS WASM</title><link>https://feed.example.com/posts/1</link><pubDate>Thu, 05 Dec 2026 04:00:00 +0000</pubDate></item>
</channel></rss>`,
		}
	case "https://redirect.example.com/feed.xml":
		return plugin.HttpFetchResult{
			ErrCode:     plugin.HttpFetchErrorPermissionDenied,
			BlockedHost: "cdn.thirdparty.example",
			ErrMsg:      "permission denied: cdn.thirdparty.example is not in Permissions.Network",
		}
	default:
		return plugin.HttpFetchResult{ErrMsg: "unexpected url " + option.URL}
	}
}

func (a *rssBridgeAPI) HttpFetchBatch(ctx context.Context, option plugin.HttpFetchBatchOption) plugin.HttpFetchBatchResult {
	results := make([]plugin.HttpFetchResult, len(option.Requests))
	for idx, req := range option.Requests {
		results[idx] = a.HttpFetch(ctx, req)
	}
	return plugin.HttpFetchBatchResult{Success: true, Results: results}
}

func TestExternalPluginRSSReaderIntegration(t *testing.T) {
	initTestWoxDirs(t)
	root := os.Getenv("WOX_TEST_PLUGIN_DIR")
	wasmPath := filepath.Join(root, "target", "wasm32-wasip1", "release", "wox_plugin_rss_reader.wasm")
	require.FileExists(t, wasmPath, "build the plugin before running its integration tests")

	manifest, err := os.ReadFile(filepath.Join(root, "plugin.json"))
	require.NoError(t, err)
	var metadata plugin.Metadata
	require.NoError(t, json.Unmarshal(manifest, &metadata))
	require.NoError(t, metadata.ValidatePermissions())
	unified := metadata.IsSupportFeature(plugin.MetadataFeatureUnifiedRefresh)
	if unified {
		require.Equal(t, "2.5.5", metadata.MinWoxVersion)
		require.NoError(t, metadata.ValidateLifecycle())
		require.NoError(t, metadata.ValidateWidgets())
		require.NotNil(t, metadata.Lifecycle)
		require.Empty(t, metadata.Lifecycle.Handler)
	} else {
		assert.Equal(t, "2.5.2", metadata.MinWoxVersion)
	}
	require.NotNil(t, metadata.Permissions)
	assert.True(t, metadata.Permissions.AllowCustomNetwork)

	pluginDir := t.TempDir()
	wasmBytes, err := os.ReadFile(wasmPath)
	require.NoError(t, err)
	require.NoError(t, os.WriteFile(filepath.Join(pluginDir, metadata.Entry), wasmBytes, 0o644))

	inst := &plugin.Instance{Metadata: metadata, PluginDirectory: pluginDir}
	bridge := &rssBridgeAPI{
		APIImpl: plugin.NewAPI(inst).(*plugin.APIImpl),
		inst:    inst,
		t:       t,
		settings: map[string]string{
			"primaryAction": "open",
			"feeds":         `[{"title":"Example","url":"https://feed.example.com/rss.xml","refreshInterval":"15","maxItems":"10"}]`,
		},
	}
	inst.API = bridge

	var promptedHosts []string
	plugin.SetNetworkPermissionReviewPresenter(func(_ context.Context, req plugin.NetworkPermissionReviewRequest) ([]bool, error) {
		promptedHosts = append(promptedHosts, req.Hosts...)
		choices := make([]bool, len(req.Hosts))
		for idx := range choices {
			choices[idx] = true
		}
		return choices, nil
	})
	defer plugin.SetNetworkPermissionReviewPresenter(nil)

	ctx := context.Background()
	host := &WasmHost{}
	loaded, err := host.LoadPlugin(ctx, metadata, pluginDir)
	require.NoError(t, err)
	wp := loaded.(*WasmPlugin)
	defer wp.close(ctx)

	require.NoError(t, wp.InitWithError(ctx, plugin.InitParams{PluginDirectory: pluginDir, API: bridge}))

	// Before permission is granted, scheduled background sync must not prompt and must skip ungranted feeds.
	background := plugin.WithBackgroundSchedule(ctx)
	if unified {
		result, err := wp.Refresh(background, plugin.RefreshOption{Scheduled: true, Widgets: []plugin.RefreshWidget{}, Candidates: []plugin.RefreshWidget{}})
		require.NoError(t, err)
		require.Empty(t, result.Snapshots)
	} else {
		require.NoError(t, wp.RunScheduled(background, "sync_feeds"))
	}
	assert.Empty(t, bridge.fetchedURLs)
	assert.Empty(t, promptedHosts)

	// Empty query before grant shows the actionable network permission prompt item.
	beforeGrant, err := wp.QueryWithError(ctx, plugin.Query{Id: "q1", SessionId: "s1", Search: ""})
	require.NoError(t, err)
	require.Len(t, beforeGrant.Results, 1)
	assert.Equal(t, "rss-network-permission", beforeGrant.Results[0].Id)

	// Simulating user saving feeds triggers OnSettingChanged -> RequestNetworkPermission -> sync.
	require.NotNil(t, bridge.settingCallback)
	bridge.settingCallback(plugin.WithTrustedSettingWrite(ctx), "feeds", bridge.settings["feeds"])
	assert.Equal(t, []string{"feed.example.com"}, promptedHosts)

	if unified {
		// Simulate a cold start with the host grant but no cached articles or sync deadlines.
		for _, key := range []string{"sync_state.json", "feed_items.json"} {
			require.True(t, bridge.DeleteCache(ctx, plugin.DeleteCacheOption{Key: key}).Success)
		}
		require.NoError(t, wp.InitWithError(ctx, plugin.InitParams{PluginDirectory: pluginDir, API: bridge}))
		bridge.fetchedURLs = nil
		home := plugin.RefreshWidget{Request: widget.Request{WidgetId: "unread-articles", InstanceId: "home"}, Surface: plugin.RefreshHomepage, Reason: widget.Background}
		desk := home
		desk.InstanceId, desk.Surface, desk.Reason = "desk", plugin.RefreshDesktop, widget.Interval
		option := plugin.RefreshOption{Widgets: []plugin.RefreshWidget{home}, Candidates: []plugin.RefreshWidget{desk}}
		cached, err := wp.Refresh(ctx, option)
		require.NoError(t, err)
		require.Len(t, cached.Snapshots, 2)
		require.Empty(t, cached.Snapshots[0].Items)
		require.Empty(t, bridge.fetchedURLs)

		option.Scheduled = true
		for range 2 {
			result, err := wp.Refresh(background, option)
			require.NoError(t, err)
			require.Len(t, result.Snapshots, 2)
			for i, card := range result.Snapshots {
				require.Equal(t, []string{"home", "desk"}[i], card.InstanceId)
				require.NoError(t, card.Validate(widget.List))
				require.Len(t, card.Items, 1)
				require.Equal(t, "Hello RSS WASM", card.Items[0].Title)
			}
			require.Equal(t, []string{"https://feed.example.com/rss.xml"}, bridge.fetchedURLs)
		}
	}

	afterGrant, err := wp.QueryWithError(ctx, plugin.Query{Id: "q2", SessionId: "s1", Search: ""})
	require.NoError(t, err)
	require.Len(t, afterGrant.Results, 1)
	assert.Equal(t, "Hello RSS WASM", afterGrant.Results[0].Title)
	assert.Equal(t, "group_unread (1)", afterGrant.Results[0].Group)

	// Default Open action opens URL and marks the item as read.
	wp.CreateActionProxy(afterGrant.Results[0].Actions[0].Id)(ctx, plugin.ActionContext{
		ResultId:       afterGrant.Results[0].Id,
		ResultActionId: afterGrant.Results[0].Actions[0].Id,
	})
	assert.Equal(t, []string{"https://feed.example.com/posts/1"}, bridge.openedURLs)

	afterRead, err := wp.QueryWithError(ctx, plugin.Query{Id: "q3", SessionId: "s1", Search: ""})
	require.NoError(t, err)
	require.Len(t, afterRead.Results, 1)
	assert.Equal(t, "group_read (1)", afterRead.Results[0].Group)

	// Redirected host blocked by HttpFetch must surface in the actionable permission prompt.
	redirectFeeds := `[{"title":"Example","url":"https://feed.example.com/rss.xml","refreshInterval":"15","maxItems":"10"},{"title":"Redirect","url":"https://redirect.example.com/feed.xml","refreshInterval":"15","maxItems":"10"}]`
	bridge.settingCallback(plugin.WithTrustedSettingWrite(ctx), "feeds", redirectFeeds)
	afterRedirect, err := wp.QueryWithError(ctx, plugin.Query{Id: "q4", SessionId: "s1", Search: ""})
	require.NoError(t, err)
	require.GreaterOrEqual(t, len(afterRedirect.Results), 2)
	assert.Equal(t, "rss-network-permission", afterRedirect.Results[0].Id)
	assert.Contains(t, afterRedirect.Results[0].SubTitle, "cdn.thirdparty.example")
}
